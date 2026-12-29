//! PL/pgSQL: DO blocks, functions and triggers, interpreted on top of the binder and executor.
//!
//! Variables live in one slot array. Every embedded expression or SQL statement is bound with
//! the visible variables as the arguments of an enclosing "function level" (the mechanism SQL
//! functions use for their parameters), so a variable reads as `Outer(1, slot)` and runs inside
//! `with_outer(values)`. Bound plans are cached per session thread.

pub mod conditions;
pub mod compile;
pub mod func;
pub mod parse;

use crate::catalog::{Function, Relation, Table};
use crate::error::{Error, Frame, PlAt, Result, code};
use crate::exec::{ExecCtx, Row, collect};
use crate::sql::binder::Binder;
use crate::sql::expr::{Expr, eval};
use crate::sql::plan::{OutCol, Plan};
use crate::types::array::ArrayValue;
use crate::types::text::format_value;
use crate::types::{DataType, Value};
use crate::sql::binder::pinned::Pinned;
use func::PlFn;
pub(crate) use func::{compiled_footprint, granted, set_compiled_bytes};
use parse::{
    Block, Condition, Decl, DeclKind, FetchKind, IntoClause, OpenSrc, PlExpr, QuerySrc, Raise,
    RaiseLevel, Stmt, StmtKind, Target, TypeSpec,
};
use pg_query::NodeEnum;
use pg_query::protobuf::Node;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

/// Postgres's stack per nested PL/pgSQL call (a recursive function of one IF and a
/// RETURN calling itself: 933 calls fit its default 2MB, 934 don't).
const PG_CALL_FRAME: usize = 2246;

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static PARSED: RefCell<HashMap<String, Arc<Block>>> = RefCell::new(HashMap::new());
    static PLANS: RefCell<HashMap<String, Rc<Compiled>>> = RefCell::new(HashMap::new());
    /// `Interp::compile_generic`'s plans of functions' expressions: by (database instance,
    /// function, expression), with their `plan_fingerprint`.
    static FN_PLANS: RefCell<HashMap<(u64, u32, usize), (u64, Rc<Compiled>)>> = RefCell::new(HashMap::new());
}

/// The first use of PL/pgSQL in a session loads it, which reserves the `plpgsql.` prefix:
/// placeholders set under it before go, with a WARNING each.
pub(crate) fn mark_loaded(ctx: &ExecCtx) {
    let warnings = ctx.sess.settings.borrow_mut().reserve_prefix("plpgsql");
    for w in warnings {
        ctx.notice(w);
    }
}

/// Compile a new function's body as its validator does (CREATE FUNCTION with
/// check_function_bodies): errors point into `sql`, the CREATE statement, and warnings
/// (`plpgsql.extra_warnings`) go to the client.
pub fn validate_function(ctx: &ExecCtx, f: &Function, sql: &str) -> Result<()> {
    mark_loaded(ctx);
    let shadow = extra_check(ctx, "shadowed_variables");
    let spec = function_spec(f, true, shadow);
    // Trigger functions take their arguments from the trigger.
    if spec.trigger != compile::Trigger::None && !f.args.is_empty() {
        let e = if spec.trigger == compile::Trigger::Dml {
            Error::new(
                code::INVALID_FUNCTION_DEFINITION,
                "trigger functions cannot have declared arguments",
            )
            .hint("The arguments of the trigger can be accessed through TG_NARGS and TG_ARGV instead.")
        } else {
            Error::new(
                code::INVALID_FUNCTION_DEFINITION,
                "event trigger functions cannot have declared arguments",
            )
        };
        return Err(e.context(format!(
            "compilation of PL/pgSQL function \"{}\" near line 1",
            f.name
        )));
    }
    compile_checked(ctx, &f.body, &spec, sql)?;
    parse::parse(&f.body).map_err(|e| body_position(compile_context(e, &f.name), sql, &f.body))?;
    func::validated(ctx, f)
}

/// Compile a DO block's body (`plpgsql_compile_inline`): its SQL is syntax-checked when
/// check_function_bodies is on; errors point into `sql`, the DO statement.
pub fn check_do(ctx: &ExecCtx, body: &str, sql: &str) -> Result<()> {
    mark_loaded(ctx);
    let check = !matches!(
        ctx.sess
            .settings
            .borrow()
            .get_raw("check_function_bodies")
            .as_deref(),
        Some("off" | "false" | "no" | "0")
    );
    let spec = compile::Spec {
        name: "inline_code_block",
        params: Vec::new(),
        set: false,
        void: true,
        procedure: false,
        dollar_zero: None,
        trigger: compile::Trigger::None,
        check_syntax: check,
        shadow: None,
    };
    compile_checked(ctx, body, &spec, sql)?;
    parse::parse(body)
        .map(|_| ())
        .map_err(|e| body_position(compile_context(e, "inline_code_block"), sql, body))
}

/// The anonymous tuple descriptor of a record variable or a caller's column list.
pub(crate) fn record_type(cols: &[OutCol]) -> DataType {
    let mut ty = DataType::row(cols.iter().map(|c| (c.name.clone(), c.ty.clone())).collect());
    if let DataType::Row(row) = &mut ty {
        Arc::make_mut(row).domains = Some(cols.iter().map(|c| c.domain).collect());
    }
    ty
}

/// convert_tuples_by_position compares fields as declared. A domain
/// and its base type differ even if the value meets the constraints.
fn row_mismatch(ctx: &ExecCtx, want: &crate::types::RowType, got: &crate::types::RowType) -> Option<String> {
    let cat = ctx.catalog();
    let want_domains = cat.row_field_domains(want);
    let got_domains = cat.row_field_domains(got);
    let want_at = |i: usize| want_domains.as_ref().and_then(|d| d.get(i).copied().flatten());
    let got_at = |i: usize| got_domains.as_ref().and_then(|d| d.get(i).copied().flatten());
    let i = want.fields.iter().zip(&got.fields).enumerate().position(|(i, ((_, w), (_, g)))| {
        let base = if w.typmod() >= 0 { w != g } else { w.without_typmod() != g.without_typmod() };
        base || ((got.oid != 0 || got_domains.is_some()) && got_at(i) != want_at(i))
    });
    // (The types come first, as far as both have columns.)
    let Some(i) = i else {
        return (want.fields.len() != got.fields.len()).then(|| {
            format!("Number of returned columns ({}) does not match expected column count ({}).", got.fields.len(), want.fields.len())
        });
    };
    let (name, w) = &want.fields[i];
    let g = &got.fields[i].1;
    let shown = |t: &DataType, d: Option<u32>| match d {
        Some(d) => cat.format_type(t, Some(d), &ctx.search_path),
        None => t.display(),
    };
    Some(format!(
        "Returned type {} does not match expected type {} in column \"{name}\" (position {}).",
        shown(g, got_at(i)),
        shown(w, want_at(i)),
        i + 1
    ))
}

/// Compile with positions moved into `sql` (`function_parse_error_transpose`); an error
/// without one says how far compiling got.
fn compile_checked(ctx: &ExecCtx, body: &str, spec: &compile::Spec, sql: &str) -> Result<()> {
    let mut env = CatalogEnv {
        ctx,
        warnings: Vec::new(),
    };
    let r = compile::compile(body, spec, &mut env);
    for w in env.warnings {
        let mut w = body_position(w, sql, body);
        if w.position.is_some() {
            // `function_parse_error_transpose`: no compilation context.
            w.context = None;
        }
        ctx.notice(w);
    }
    match r {
        Ok(_) => Ok(()),
        Err(f) => {
            let e = body_position(f.err, sql, body);
            Err(if e.position.is_some() {
                e
            } else {
                e.context(format!(
                    "compilation of PL/pgSQL function \"{}\" near line {}",
                    spec.name, f.line
                ))
            })
        }
    }
}


/// Compile `f` as called (its parameters' actual types). `pseudo_array`: an `anyarray`
/// parameter is that pseudo-type itself (a statistics column passed), which can't be accepted.
fn compile_spec(ctx: &ExecCtx, f: &Function, pseudo_array: bool) -> Result<()> {
    compile_spec_warned(ctx, f, pseudo_array).map(|_| ())
}

/// `compile_spec`, and whether compiling warned (whether or not the warning was shown).
fn compile_spec_warned(ctx: &ExecCtx, f: &Function, pseudo_array: bool) -> Result<bool> {
    let mut spec = function_spec(f, false, None);
    if pseudo_array {
        for (p, (_, t, _)) in spec.params.iter_mut().zip(f.all_params()) {
            if t == DataType::AnyArray {
                p.ty = var_type(&t);
            }
        }
    }
    let mut env = CatalogEnv {
        ctx,
        warnings: Vec::new(),
    };
    let r = compile::compile(&f.body, &spec, &mut env);
    let warned = !env.warnings.is_empty();
    for w in std::mem::take(&mut env.warnings) {
        if w.code == code::NONSTANDARD_USE_OF_ESCAPE_CHARACTER {
            ctx.notice(w);
        }
    }
    if let Err(fail) = r {
        let mut e = fail.err;
        if let Some(p) = e.position {
            e = e.internal_query(p, &f.body);
        }
        return Err(e.context(format!(
            "compilation of PL/pgSQL function \"{}\" near line {}",
            f.name, fail.line
        )));
    }
    Ok(warned)
}

/// Whether `plpgsql.extra_errors` / `plpgsql.extra_warnings` ask for `check` now: `Some(true)`
/// when it's an error, `Some(false)` when a warning.
fn extra_check(ctx: &ExecCtx, check: &str) -> Option<bool> {
    let st = ctx.sess.settings.borrow();
    let asked = |name: &str| {
        let v = st.get_str(name).unwrap_or_default();
        v.eq_ignore_ascii_case("all") || v.split(',').any(|t| t.trim().trim_matches('"').eq_ignore_ascii_case(check))
    };
    if asked("plpgsql.extra_errors") {
        Some(true)
    } else {
        asked("plpgsql.extra_warnings").then_some(false)
    }
}

/// What compiling a function knows of it: its parameters and result.
fn function_spec(f: &Function, validate: bool, shadow: Option<bool>) -> compile::Spec<'_> {
    let params: Vec<compile::Param> = f
        .all_params()
        .into_iter()
        .map(|(name, ty, mode)| compile::Param {
            name,
            // Polymorphic types compile as the actual ones (integers when validating).
            ty: if ty.is_polymorphic() {
                compile::VarType::scalar("integer")
            } else {
                var_type(&ty)
            },
            mode,
        })
        .collect();
    let outs = params.iter().any(|p| matches!(p.mode, 'o' | 'b' | 't'));
    compile::Spec {
        name: &f.name,
        params,
        set: f.returns_set,
        void: f.ret == DataType::Void,
        procedure: f.procedure,
        dollar_zero: (f.ret.is_polymorphic() && !outs).then(|| compile::VarType::scalar("integer")),
        trigger: if f.ret == DataType::Trigger {
            compile::Trigger::Dml
        } else if is_event_trigger_type(&f.ret) {
            compile::Trigger::Event
        } else {
            compile::Trigger::None
        },
        check_syntax: validate,
        shadow,
    }
}

/// A type as compiling sees it: a record variable's, a scalar's, or a pseudo-type.
fn var_type(t: &DataType) -> compile::VarType {
    let kind = match t {
        DataType::Row(_) | DataType::Record => compile::TypeKind::Rec,
        t if t.category() == crate::types::Category::Pseudo => compile::TypeKind::Pseudo,
        _ => compile::TypeKind::Scalar,
    };
    compile::VarType {
        kind,
        refcursor: *t == DataType::Refcursor,
        collatable: t.collatable(),
        name: t.display(),
    }
}

/// The catalog, for the types and collations a body declares.
struct CatalogEnv<'a> {
    ctx: &'a ExecCtx<'a>,
    warnings: Vec<Error>,
}

impl compile::Env for CatalogEnv<'_> {
    fn resolve(&mut self, t: compile::TypeRef) -> Result<compile::VarType> {
        let cat = self.ctx.catalog();
        let spec = match t {
            compile::TypeRef::Name(raw) => {
                let n = raw.trim();
                // A syntax error points into the name (`typeStringToTypeName`).
                const PREFIX: &str = "SELECT NULL::";
                if let Err(mut e) = crate::sql::parse::parse(&format!("{PREFIX}{n}")) {
                    e.position = e
                        .position
                        .map(|p| p.saturating_sub(PREFIX.len() as u32).max(1));
                    return Err(e.context(format!("invalid type name \"{raw}\"")));
                }
                let r = resolve_spec(&cat, &self.ctx.search_path, &TypeSpec::Named(n.to_string()))
                    .map_err(|mut e| {
                        e.position = None;
                        if n.ends_with(']')
                            && e.code == code::UNDEFINED_OBJECT
                            && let Some(m) = e.message.strip_suffix("\" does not exist")
                            && !m.ends_with("[]")
                        {
                            e.message = format!("{m}[]\" does not exist");
                        }
                        e
                    })?;
                return Ok(var_type(&r.0));
            }
            compile::TypeRef::Row(names) => TypeSpec::RowType(names.join(".")),
            compile::TypeRef::Column(names) => TypeSpec::TypeOf(names.to_vec()),
        };
        let (ty, ..) = resolve_spec(&cat, &self.ctx.search_path, &spec)?;
        Ok(var_type(&ty))
    }

    fn collation(&mut self, names: &[String]) -> Result<()> {
        let cat = self.ctx.catalog();
        crate::types::collation::resolve(&cat, &self.ctx.search_path, names)?
            .map(|_| ())
            .ok_or_else(|| crate::types::collation::no_such_collation(names))
    }

    fn warning(&mut self, e: Error) {
        self.warnings.push(e);
    }
}

/// The row type of table (or system catalog) `rel`, as `table%ROWTYPE` gives it.
/// A declared type naming no variable: a SQL type, `table%ROWTYPE`, `table.column%TYPE`; the
/// domain (or array of one) it names.
fn resolve_spec(
    cat: &crate::catalog::Catalog,
    path: &crate::catalog::names::SearchPath,
    t: &TypeSpec,
) -> Result<(DataType, Option<u32>)> {
    // A table's (or system catalog's) name and columns: (name, type, domain).
    type Cols = Vec<(String, DataType, Option<u32>)>;
    let parts = |name: &str| -> Vec<String> {
        name
            .split('.')
            .map(|p| {
                if p.starts_with('"') {
                    p.trim_matches('"').to_string()
                } else {
                    p.to_lowercase()
                }
            })
            .collect()
    };
    let table = |name: &str| -> Result<(String, Cols)> {
        let parts = parts(name);
        let (schema, rel) = if parts.len() > 1 {
            (Some(parts[0].as_str()), parts[1].as_str())
        } else {
            (None, parts[0].as_str())
        };
        if let Some(Relation::Table(t)) = cat.find(schema, rel, path)? {
            let cols = t
                .columns
                .iter()
                .map(|c| (c.name.clone(), c.ty.clone(), c.domain));
            return Ok((t.name.clone(), cols.collect()));
        }
        match crate::catalog::system::SysTable::lookup(schema, rel, path) {
            Some(st) => {
                let cols = st.columns();
                let cols = cols.iter().map(|(n, t)| (n.clone(), t.clone(), None));
                Ok((rel.to_string(), cols.collect()))
            }
            None => Err(Error::new(
                code::UNDEFINED_TABLE,
                format!("relation \"{name}\" does not exist"),
            )),
        }
    };
    let row = |cols: Cols| DataType::row(cols.into_iter().map(|c| (c.0, c.1)).collect());
    match t {
        TypeSpec::Record => Ok((DataType::Record, None)),
        TypeSpec::ArrayOf(inner) => {
            resolve_spec(cat, path, inner).map(|(t, _)| (DataType::array_of(t), None))
        }
        // (The relation's own row type.)
        TypeSpec::RowType(name) => {
            let parts = parts(name);
            let (schema, rel) = if parts.len() > 1 { (Some(parts[0].as_str()), parts[1].as_str()) } else { (None, parts[0].as_str()) };
            let oid = match cat.find(schema, rel, path)? {
                Some(Relation::Table(t)) => Some(t.oid),
                Some(Relation::View(v)) => Some(v.oid),
                _ => None,
            };
            match oid.and_then(|oid| cat.row_type_of(oid)) {
                Some(ty) => Ok((ty, None)),
                None => table(name).map(|(_, cols)| (row(cols), None)),
            }
        }
        TypeSpec::TypeOf(parts) => {
            if parts.len() >= 2 {
                let (rel, col) = (parts[..parts.len() - 1].join("."), &parts[parts.len() - 1]);
                let (name, cols) = table(&rel)?;
                return match cols.into_iter().find(|c| c.0 == *col) {
                    Some(c) => Ok((c.1, c.2)),
                    None => Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{col}\" of relation \"{name}\" does not exist"),
                    )),
                };
            }
            Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("variable \"{}\" does not exist", parts.join(".")),
            ))
        }
        TypeSpec::Named(name) => {
            let stmts =
                crate::sql::parse::parse(&format!("SELECT NULL::{name}")).map_err(internal_pos)?;
            let tn =
                stmts
                    .first()
                    .and_then(|s| s.stmt.as_deref())
                    .and_then(|n| match n.node.as_ref() {
                        Some(NodeEnum::SelectStmt(s)) => {
                            s.target_list.first().and_then(|t| match t.node.as_ref() {
                                Some(NodeEnum::ResTarget(r)) => {
                                    r.val.as_deref().and_then(|v| match v.node.as_ref() {
                                        Some(NodeEnum::TypeCast(tc)) => tc.type_name.clone(),
                                        _ => None,
                                    })
                                }
                                _ => None,
                            })
                        }
                        _ => None,
                    });
            let Some(tn) = tn else {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!("syntax error at or near \"{name}\""),
                ));
            };
            match crate::sql::binder::resolve_type_name(cat, path, &tn) {
                Ok((ty, domain)) => Ok((ty, domain)),
                // A table name is also its row type.
                Err(e) => table(name)
                    .map(|(_, cols)| (row(cols), None))
                    .map_err(|_| e),
            }
        }
    }
}

/// Turn a body-relative error position into one into `sql`, the statement holding `body`.
pub fn body_position(mut e: Error, sql: &str, body: &str) -> Error {
    e.position = match (e.position, sql.find(body)) {
        (Some(p), Some(at)) if !body.is_empty() => Some(at as u32 + p),
        // A quoted body (`match_prosrc_to_literal`), in the text as sent.
        (Some(p), None) if !body.is_empty() => {
            let sent = crate::sql::scs::source_of(sql, None);
            let q = sent.as_deref().unwrap_or(sql);
            let cursor = body[..(p as usize - 1).min(body.len())].chars().count() + 1;
            crate::sql::scs::prosrc_position(q, body, cursor).map(|c| {
                // As a byte position, like the one found directly.
                q.char_indices().nth(c - 1).map_or(q.len(), |(b, _)| b) as u32 + 1
            })
        }
        _ => None,
    };
    e
}

/// A compile error without a position says how far compiling got
/// (`plpgsql_compile_error_callback`).
fn compile_context(e: Error, name: &str) -> Error {
    if e.position.is_some() {
        return e;
    }
    e.context(format!(
        "compilation of PL/pgSQL function \"{name}\" near line {}",
        parse::latest_line()
    ))
}

fn parsed(body: &str, name: &str) -> Result<Arc<Block>> {
    // A DO block is scanned anew each time, under the standard_conforming_strings it runs
    // with: the same body run before under the other setting scanned its strings apart.
    let key = if name == "inline_code_block" {
        format!("DO#{}#{body}", crate::sql::scs::opts().standard_strings)
    } else {
        body.to_string()
    };
    if let Some(b) = PARSED.with(|p| p.borrow().get(&key).cloned()) {
        return Ok(b);
    }
    let b = Arc::new(parse::parse(body).map_err(|e| compile_context(e, name))?);
    PARSED.with(|p| {
        let mut p = p.borrow_mut();
        if p.len() > 256 {
            p.clear();
        }
        p.insert(key, b.clone());
    });
    Ok(b)
}

/// Errors inside PL/pgSQL point into the statement's own text, not the caller's query.
fn internal_pos(mut e: Error) -> Error {
    e.position = None;
    e
}

struct DepthGuard {
    _frame: crate::stack::FnFrame,
}

impl DepthGuard {
    /// (The stack bounds the nesting, as in Postgres: check_stack_depth, with its frames,
    /// summed with the SQL functions' running between them.)
    fn enter() -> Result<DepthGuard> {
        let f = crate::stack::FnFrame::enter(PG_CALL_FRAME)?;
        DEPTH.with(|x| x.set(x.get() + 1));
        Ok(DepthGuard { _frame: f })
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        DEPTH.with(|x| x.set(x.get().saturating_sub(1)));
    }
}

/// Run a DO block.
/// `atomic`: transaction control isn't allowed (inside a transaction block).
pub fn run_do(ctx: &ExecCtx, body: &str, atomic: bool) -> Result<()> {
    mark_loaded(ctx);
    let _g = DepthGuard::enter()?;
    let _own = crate::exec::NoTransitions::enter(ctx);
    let func = Arc::new(PlFn::new(ctx, None, body, func::Called::default())?);
    ctx.sess.framed(
        Frame::Pl {
            sig: func.sig.clone(),
            at: PlAt::Function,
        },
        |frame| {
            let mut it = Interp::new(ctx, &func, "inline_code_block", DataType::Void, false);
            it.frame = frame;
            it.atomic = atomic;
            it.found = it.push_var("found", DataType::Bool, Value::Bool(false));
            match it.block(&func.block).map_err(internal_pos)? {
                Flow::Continue(_) => Err(Error::new(
                    code::SYNTAX_ERROR,
                    "CONTINUE cannot be used outside a loop",
                )),
                _ => Ok(()),
            }
        },
    )
}

/// A SECURITY DEFINER function runs as its owner until it returns.
pub(crate) struct DefinerGuard<'a>(Option<&'a std::cell::RefCell<Vec<u32>>>);

impl<'a> DefinerGuard<'a> {
    fn enter(ctx: &'a ExecCtx, f: &Function) -> DefinerGuard<'a> {
        DefinerGuard::of(ctx, f.security_definer.then_some(f.owner))
    }

    /// `role` is the session's user until the guard goes (None: who it is).
    pub(crate) fn of(ctx: &'a ExecCtx, role: Option<u32>) -> DefinerGuard<'a> {
        let Some(role) = role else { return DefinerGuard(None) };
        ctx.sess.definer.borrow_mut().push(role);
        DefinerGuard(Some(&ctx.sess.definer))
    }
}

impl Drop for DefinerGuard<'_> {
    fn drop(&mut self) {
        if let Some(d) = self.0 {
            d.borrow_mut().pop();
        }
    }
}

/// Call a PL/pgSQL function (or a SQL one run statement by statement); returns its result
/// rows (one row unless it returns a set).
pub fn call_function(ctx: &ExecCtx, f: &Function, args: Vec<Value>) -> Result<Vec<Row>> {
    call_function_coll(ctx, f, args, None)
}

/// `call_function` with the call's input collation (`fn_collation`), which the function's
/// collatable variables take.
pub fn call_function_coll(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    coll: Option<&str>,
) -> Result<Vec<Row>> {
    // A non-volatile function's queries see the calling query's snapshot; a volatile one's
    // each take their own.
    let start = std::time::Instant::now();
    if ctx.sess.nobodys() {
        return Err(crate::error::internal(format!("function {} would run with the engine's own rights", f.name)));
    }
    // (Its statements are its own, also where a stored definition's constants are folded.)
    let _open = crate::catalog::seal::seal(false);
    let run = || ctx.in_function(f.volatility != 'v', || call_function_in(ctx, f, args, coll));
    let r = crate::types::cast::in_world(crate::types::cast::CastWorld::Catalog, run);
    // pgstat_end_function_usage (not for a call that failed).
    if r.is_ok() {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        crate::exec::pgstat::count_function(ctx, f.oid, &f.language, ms);
    }
    r
}

fn call_function_in(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    coll: Option<&str>,
) -> Result<Vec<Row>> {
    with_config(ctx, f, |ctx, f| {
        if f.language == "sql" {
            // Its statements run in the caller's context: their rows aren't the caller's.
            let processed = ctx.processed.get();
            let r = call_sql(ctx, f, args);
            ctx.processed.set(processed);
            return r;
        }
        // LANGUAGE internal: prosrc names the built-in function to run.
        if f.language == "internal" {
            return call_internal(ctx, f, args);
        }
        mark_loaded(ctx);
        call_routine(ctx, f, args, true, coll)
    })
}

/// Run the built-in LANGUAGE internal function `f` names (prosrc) over `args`.
fn call_internal(ctx: &ExecCtx, f: &Function, args: Vec<Value>) -> Result<Vec<Row>> {
    let _d = DefinerGuard::enter(ctx, f);
    let caller = ctx;
    let resynced = ctx.path_stale().then(|| ctx.resynced());
    let ctx = resynced.as_ref().unwrap_or(ctx);
    // (By its SQL name: more than one can share a C function.)
    let symbol = f.body.trim();
    let sigs = crate::catalog::system::builtin_proc_sigs();
    let name = crate::catalog::system::builtin_by_prosrc(symbol)
        .and_then(|oid| sigs.iter().find(|s| s.oid == oid))
        .map_or(symbol, |s| s.name);
    let one = Function {
        language: "sql".into(),
        body: format!(
            "SELECT pg_catalog.{}({})",
            crate::catalog::quote_ident(name),
            (1..=args.len()).map(|i| format!("${i}")).collect::<Vec<_>>().join(", ")
        ),
        ..f.clone()
    };
    let consts: Vec<Expr> = args.iter().zip(&f.args).map(|(v, (_, t))| Expr::Const(v.clone(), t.clone())).collect();
    let mut b = Binder::new(ctx, Vec::new());
    b.sql_fn_statement = true;
    let (plan, cols) = crate::sql::scs::quietly(|| b.bind_user_body(&one, &consts))?;
    let (plan, cols) = sql_result_plan(&mut b, f, Arc::new(plan), cols)?;
    let rows = ctx.with_outer(Rc::new(args), || collect(&plan, ctx, None));
    if let Some(c) = &resynced {
        caller.notices.borrow_mut().extend(c.notices.borrow_mut().drain(..));
    }
    sql_result(ctx, f, (rows?, cols))
}

/// Run `run` with a function's SET clauses in effect (and a context seeing them); `run` gets
/// the function without them.
pub(crate) fn with_config<T>(
    ctx: &ExecCtx,
    f: &Function,
    run: impl FnOnce(&ExecCtx, &Function) -> Result<T>,
) -> Result<T> {
    if f.config.is_empty() {
        return run(ctx, f);
    }
    let _g = ConfigGuard::enter(ctx, f)?;
    let plain = Function {
        config: Vec::new(),
        ..f.clone()
    };
    let child = ctx.refreshed();
    let r = run(&child, &plain);
    ctx.notices
        .borrow_mut()
        .extend(child.notices.borrow_mut().drain(..));
    r
}

/// A function's SET clauses hold while it runs, at a GUC nest level of their own: then the
/// earlier values come back, while what the function SET itself stays (as in Postgres).
struct ConfigGuard<'a> {
    settings: &'a RefCell<crate::session::settings::Settings>,
    level: usize,
}

impl<'a> ConfigGuard<'a> {
    fn enter(ctx: &'a ExecCtx, f: &Function) -> Result<ConfigGuard<'a>> {
        let level = ctx.sess.settings.borrow_mut().push_nest();
        let g = ConfigGuard {
            settings: &ctx.sess.settings,
            level,
        };
        for c in &f.config {
            let (name, value) = c.split_once('=').unwrap_or((c, ""));
            let value = if name.eq_ignore_ascii_case("default_text_search_config") {
                crate::catalog::tsearch::check_ts_config_setting(
                    &ctx.catalog(),
                    value,
                    &ctx.search_path,
                )?
            } else {
                value.to_string()
            };
            // (As its owner already, a SECURITY DEFINER function's: fmgr_security_definer.)
            let cat = ctx.rights_catalog();
            if let Some(identity) = crate::session::identity::Identity::named(name) {
                let allowed = ctx.sess.allow(&cat, identity, Some(&value), f.security_definer)?;
                g.settings.borrow_mut().act_as(allowed, crate::session::settings::ActAs::Saved);
                continue;
            }
            let _d = DefinerGuard::enter(ctx, f);
            let may = ctx.sess.may_set(&cat, name);
            g.settings.borrow_mut().set_saved(name, &value, may)?;
        }
        Ok(g)
    }
}

impl Drop for ConfigGuard<'_> {
    fn drop(&mut self) {
        self.settings.borrow_mut().pop_nest(self.level);
    }
}

/// choose_custom_plan for statement `stmt` of SQL function `f` called with `args`
/// (functions.c's plan sources live for the session, per function): plan_cache_mode
/// first, a custom plan the first five times, then the generic one when it costs less than
/// their average (`generic_cost` finds its cost the first time it is asked).
fn sql_fn_custom(
    ctx: &ExecCtx,
    f: &Function,
    stmt: usize,
    args: &[Value],
    generic_cost: impl FnOnce() -> Result<f64>,
) -> Result<bool> {
    use crate::session::state::SqlFnPlans;
    if args.is_empty() {
        return Ok(false);
    }
    match ctx.sess.settings.borrow().get_str("plan_cache_mode") {
        Some("force_generic_plan") => return Ok(false),
        Some("force_custom_plan") => return Ok(true),
        _ => {}
    }
    let key = (f.oid, stmt);
    let (known, avg) = {
        let mut plans = ctx.sess.sql_fn_plans.borrow_mut();
        // (A session keeps at most 4,096 functions' counters.)
        if plans.len() >= 4096 && !plans.contains_key(&key) {
            plans.clear();
        }
        let p = plans.entry(key).or_default();
        if *p.body != *f.body {
            *p = SqlFnPlans {
                body: Arc::from(f.body.as_str()),
                ..SqlFnPlans::default()
            };
        }
        if p.custom < 5 {
            return Ok(true);
        }
        (p.generic_cost, p.custom_cost / p.custom as f64)
    };
    let generic = match known {
        Some(c) => c,
        None => {
            let c = generic_cost()?;
            if let Some(p) = ctx.sess.sql_fn_plans.borrow_mut().get_mut(&key) {
                p.generic_cost = Some(c);
            }
            c
        }
    };
    Ok(generic >= avg)
}

/// A custom plan of statement `stmt` of `f` was built, costing `cost` with its planning.
/// The others' cost before it.
fn sql_fn_custom_built(ctx: &ExecCtx, f: &Function, stmt: usize, cost: f64) -> Option<f64> {
    let mut plans = ctx.sess.sql_fn_plans.borrow_mut();
    let p = plans.get_mut(&(f.oid, stmt))?;
    p.custom += 1;
    let before = p.custom_cost;
    p.custom_cost += cost;
    Some(before)
}

/// The custom plan built last isn't the one that runs, and doesn't count (`Session::planned_again`).
fn sql_fn_uncounted(ctx: &ExecCtx, f: &Function, stmt: usize, before: Option<f64>) {
    if let Some(cost) = before
        && let Some(p) = ctx.sess.sql_fn_plans.borrow_mut().get_mut(&(f.oid, stmt))
    {
        (p.custom, p.custom_cost) = (p.custom - 1, cost);
    }
}

/// cached_plan_cost of a SQL function statement's plan, run over `args`.
fn sql_fn_cost(ctx: &ExecCtx, args: &[Value], plan: &Arc<Plan>, rtes: usize, custom: bool) -> Result<f64> {
    ctx.with_outer(Rc::new(args.to_vec()), || {
        Ok(crate::session::plan_cost_estimate(ctx, plan, rtes, custom))
    })
}

/// GetCachedPlan for statement `stmt` of SQL function `f` called with `args`: a custom plan
/// (`bind(true)`) or the generic one (`bind(false)`), as `sql_fn_custom` chooses.
fn sql_fn_planned<B, C>(
    ctx: &ExecCtx,
    f: &Function,
    stmt: usize,
    args: &[Value],
    bind: impl Fn(bool) -> Result<(B, Plan, C, usize)>,
) -> Result<((B, Arc<Plan>, C), Option<f64>)> {
    let mut generic = None;
    let custom = sql_fn_custom(ctx, f, stmt, args, || {
        let (b, plan, cols, _) = bind(false)?;
        let plan = Arc::new(plan);
        let c = sql_fn_cost(ctx, args, &plan, 0, false)?;
        generic = Some((b, plan, cols));
        Ok(c)
    })?;
    if !custom {
        return match generic {
            Some(g) => Ok((g, None)),
            None => bind(false).map(|(b, plan, cols, _)| ((b, Arc::new(plan), cols), None)),
        };
    }
    let (b, plan, cols, rtes) = bind(true)?;
    let plan = Arc::new(plan);
    let c = sql_fn_cost(ctx, args, &plan, rtes, true)?;
    let before = sql_fn_custom_built(ctx, f, stmt, c);
    Ok(((b, plan, cols), before))
}

/// The function's statement in `p`, the plan of a call's body: without the binder's
/// projection of the result (and a scalar call's LIMIT 1), which the plan cache's costs
/// don't see.
pub(crate) fn statement_plan(p: &Arc<Plan>, scalar: bool) -> &Arc<Plan> {
    let p = match &**p {
        Plan::Project { input, .. } => input,
        _ => p,
    };
    match &**p {
        Plan::Limit {
            input,
            limit: Some(Expr::Const(Value::Int8(1), _)),
            offset: None,
            ..
        } if scalar => input,
        _ => p,
    }
}

/// The plan a SQL function call bound with its statement runs (`Plan::Context`, GetCachedPlan
/// as functions.c calls it): a custom plan over the arguments, the innermost outer row, or
/// None for the generic plan bound with the statement.
pub(crate) fn sql_fn_context_plan(
    ctx: &ExecCtx,
    c: &crate::sql::plan::SqlFnCustom,
    generic: &Arc<Plan>,
) -> Result<Option<(Arc<Plan>, crate::sql::binder::perms::Perms)>> {
    // (No ParamListInfo without arguments: always the generic one.)
    if c.arg_types.is_empty() {
        return Ok(None);
    }
    let args = sql_fn_args(ctx, c)?;
    let f = &*c.func;
    let scalar = matches!(c.place, crate::sql::plan::SqlFnPlace::Scalar);
    let generic_cost = || sql_fn_cost(ctx, &args, statement_plan(generic, scalar), 0, false);
    if !sql_fn_custom(ctx, f, 0, &args, generic_cost)? {
        return Ok(None);
    }
    let (plan, rtes, perms) = crate::sql::binder::Binder::custom_sql_fn(ctx, c, &args)?;
    let plan = Arc::new(plan);
    let cost = sql_fn_cost(ctx, &args, statement_plan(&plan, scalar), rtes, true)?;
    sql_fn_custom_built(ctx, f, 0, cost);
    Ok(Some((plan, perms)))
}

/// What the dates in statement `stmt` of SQL function `f` said when the session first ran it: while its pg_proc row is
/// the same (another body, setting, owner or right makes another function of it).
pub(crate) fn sql_fn_pinned(ctx: &ExecCtx, f: &Function, stmt: usize) -> Arc<Pinned> {
    match ctx.sess.sql_fn_pinned.borrow().get(&(f.oid, stmt)) {
        Some((row, p)) if ctx.with_catalog(|c| c.functions.get(&f.oid).is_some_and(|now| row.is(ctx.sess.db.instance, c, now))) => {
            p.settle(ctx);
            p.clone()
        }
        _ => Default::default(),
    }
}

/// The statement was bound with `p` from `sql_fn_pinned`: kept for the session, if it has dates.
pub(crate) fn sql_fn_pin(ctx: &ExecCtx, f: &Function, stmt: usize, p: &Arc<Pinned>, perms: &crate::sql::binder::perms::Perms) {
    if !p.any() {
        return;
    }
    ctx.with_catalog(|c| p.analysed(c, perms));
    let mut kept = ctx.sess.sql_fn_pinned.borrow_mut();
    if kept.get(&(f.oid, stmt)).is_some_and(|k| Arc::ptr_eq(&k.1, p)) {
        return;
    }
    if kept.len() >= 4096 {
        kept.clear();
    }
    if let Some(row) = ctx.with_catalog(|c| func::FnRow::of(ctx.sess.db.instance, c, f.oid)) {
        kept.insert((f.oid, stmt), (row, p.clone()));
    }
}

/// The arguments of the call whose statement `c` is: the innermost outer row.
pub(crate) fn sql_fn_args(ctx: &ExecCtx, c: &crate::sql::plan::SqlFnCustom) -> Result<Vec<Value>> {
    (0..c.arg_types.len()).map(|i| ctx.outer_value(1, i)).collect()
}

/// Statement `c` of a call bound again: its relations changed since the calling statement was. (In
/// `ctx`; the arguments are the call's, whose row is `call`'s.)
pub(crate) fn sql_fn_again(ctx: &ExecCtx, call: &ExecCtx, c: &crate::sql::plan::SqlFnCustom) -> Result<(Arc<Plan>, crate::sql::binder::perms::Perms)> {
    let (plan, _, perms) = crate::sql::binder::Binder::custom_sql_fn(ctx, c, &sql_fn_args(call, c)?)?;
    Ok((Arc::new(plan), perms))
}

/// A body's plan, as `bind` makes it, with its relations locked and its privileges checked.
#[allow(clippy::type_complexity)]
fn body_locked(ctx: &ExecCtx, bind: impl Fn(&mut Binder) -> Result<(Plan, Vec<OutCol>)>) -> Result<(Arc<Plan>, Vec<OutCol>, crate::sql::binder::perms::Perms)> {
    let made = |ctx: &ExecCtx| {
        let mut b = Binder::new(ctx, Vec::new());
        let (plan, cols) = bind(&mut b)?;
        b.perms.add_plan_locks(&plan, &b.cat, b.expanded);
        Ok((Arc::new(plan), cols, b.perms))
    };
    let r = crate::sql::binder::perms::locked(ctx, made(ctx)?, |m| &m.2, made)?;
    crate::sql::binder::perms::check(&r.2, ctx)?;
    Ok(r)
}

/// Run a SQL function's statements in order over `args`; the last one's rows are the result,
/// shaped like `call_function`'s.
fn call_sql(ctx: &ExecCtx, f: &Function, args: Vec<Value>) -> Result<Vec<Row>> {
    use crate::sql::binder::sql_fn_frame;
    let _d = DefinerGuard::enter(ctx, f);
    let stmts = crate::sql::parse::parse_body(f);
    for w in crate::sql::scs::take_warnings() {
        ctx.notice(w);
    }
    let stmts = stmts?;
    let consts: Vec<Expr> = args
        .iter()
        .zip(&f.args)
        .map(|(v, (_, t))| Expr::Const(v.clone(), t.clone()))
        .collect();
    let mut last: (Vec<Row>, Vec<OutCol>) = (Vec::new(), Vec::new());
    let mut result = None;
    let caller = ctx;
    for (i, raw) in stmts.iter().enumerate() {
        let Some(node) = raw.stmt.as_deref() else {
            continue;
        };
        // Each statement is planned when it is reached (PostgreSQL 18's functions.c), under
        // the search path an earlier one may have set; and again (`perms::locked`), if a lock it
        // takes lets in what changed its relations.
        let again = Cell::new(false);
        let r = loop {
            again.set(false);
            let resynced = (caller.path_stale() || caller.names_stale()).then(|| caller.resynced());
            let ctx = resynced.as_ref().unwrap_or(caller);
            let text = crate::sql::parse::stmt_text(&f.body, raw)
                .trim_end_matches(';')
                .to_string();
            // Where the statement starts in the body: positions in it are the body's.
            let off = crate::sql::parse::stmt_offset(&f.body, raw);
            let at = crate::error::SqlFnAt::Statement(i + 1);
            let final_stmt = i + 1 == stmts.len();
            let r = ctx.sess.framed(sql_fn_frame(f, at), |_| {
                let r = (|| -> Result<Option<Vec<Row>>> {
                    let _frame = crate::stack::FnFrame::enter(crate::stack::PG_SQL_FN_FRAME)?;
                    let ctas = crate::sql::binder::ast::select_into_as_ctas(node);
                    match ctas.as_ref().unwrap_or(node).node.as_ref() {
                        Some(
                            NodeEnum::SelectStmt(_)
                            | NodeEnum::InsertStmt(_)
                            | NodeEnum::UpdateStmt(_)
                            | NodeEnum::DeleteStmt(_)
                            | NodeEnum::MergeStmt(_),
                        ) => {
                            let one = Function {
                                body: text.clone(),
                                body_at: off,
                                ..f.clone()
                            };
                            let bind = |custom: bool| {
                                let mut b = Binder::new(ctx, Vec::new());
                                b.sql_fn_statement = true;
                                let pinned = sql_fn_pinned(ctx, f, i);
                                b.pinned = Some(pinned.clone());
                                // A custom plan: the arguments are constants, folded while
                                // planning (and while inlining the calls over them).
                                b.fold_args = custom;
                                let (plan, cols) =
                                    crate::sql::scs::quietly(|| b.bind_sql_fn_statement(&one, &consts))?;
                                sql_fn_pin(ctx, f, i, &pinned, &b.perms);
                                let rtes = b.hidden_rtes;
                                Ok((b, plan, cols, rtes))
                            };
                            let ((mut b, mut plan, mut cols), before) = sql_fn_planned(ctx, f, i, &args, bind)?;
                            b.perms.add_plan_locks(&plan, &b.cat, b.expanded);
                            if !crate::sql::binder::perms::lock(&b.perms, ctx)? {
                                sql_fn_uncounted(ctx, f, i, before);
                                again.set(true);
                                return Ok(None);
                            }
                            // check_sql_fn_retval, as the function's statements are planned.
                            if final_stmt {
                                crate::sql::binder::check_sql_retval(
                                    &b.cat,
                                    &ctx.search_path,
                                    f,
                                    Some(&cols),
                                )?;
                                (plan, cols) = sql_result_plan(&mut b, f, plan, cols)?;
                            }
                            if f.volatility != 'v' && let Some(tag) = b.perms.not_read_only() {
                                return Err(crate::session::cmdtag::not_allowed(tag));
                            }
                            crate::sql::binder::perms::check(&b.perms, ctx)?;
                            let run = || {
                                ctx.with_outer(Rc::new(args.clone()), || collect(&plan, ctx, None))
                            };
                            // auto_explain.log_nested_statements: the statement's own executor
                            // run (an inlined call has none).
                            let ae = if crate::log::logs_nested() {
                                crate::ext::auto_explain::start(&ctx.sess.settings.borrow(), true)
                            } else {
                                None
                            };
                            let ae_instr = ae.as_ref().filter(|a| a.opts.analyze).map(|_| {
                                let i = Rc::new(crate::exec::Instr::default());
                                (ctx.instr.replace(Some(i.clone())), i)
                            });
                            // Each statement of a volatile function is a command of its own.
                            let started = std::time::Instant::now();
                            let rows = ctx.temp_cleanup.statement(|| {
                                if f.volatility == 'v' {
                                    ctx.routine_command(|| ctx.new_statement(run))
                                } else {
                                    ctx.statement(run)
                                }
                            });
                            let instr = ae_instr.map(|(outer, i)| {
                                *ctx.instr.borrow_mut() = outer;
                                i
                            });
                            let rows = rows?;
                            if let Some(a) = &ae {
                                sql_fn_explain(ctx, f, a, &plan, b.hidden_rtes, &args, instr.as_deref(), started);
                            }
                            sql_fn_pgss(ctx, f, &text, rows.len() as u64, started);
                            if final_stmt {
                                last = (rows, cols);
                                return sql_result(ctx, f, std::mem::take(&mut last)).map(Some);
                            }
                        }
                        Some(NodeEnum::TransactionStmt(t)) => {
                            let tag = crate::session::ddl::transaction_tag(t);
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!("{tag} is not allowed in an SQL function"),
                            ));
                        }
                        // (init_execution_state, once the statement is planned.)
                        Some(n) if f.volatility != 'v' && !client_copy(n) => {
                            return Err(crate::session::cmdtag::not_allowed(&crate::session::cmdtag::command_tag(n)));
                        }
                        Some(NodeEnum::DoStmt(d)) => run_do(ctx, &do_body(d)?, true)?,
                        Some(NodeEnum::CallStmt(c)) => sql_fn_call(ctx, f, c, &consts, &args)?,
                        // DECLARE: its query reads the arguments as parameters.
                        Some(n @ NodeEnum::DeclareCursorStmt(_)) => {
                            let params: Vec<(Value, DataType)> = args
                                .iter()
                                .cloned()
                                .zip(f.args.iter().map(|a| a.1.clone()))
                                .collect();
                            if let Some(r) =
                                crate::session::cursor::spi_cursor_stmt(ctx, n, &f.body, &params)
                            {
                                r?;
                            }
                        }
                        // SHOW: the setting is read (its row goes nowhere in a procedure).
                        Some(NodeEnum::VariableShowStmt(v)) => {
                            let started = std::time::Instant::now();
                            ctx.sess.show(&v.name)?;
                            sql_fn_pgss(ctx, f, &text, 0, started);
                        }
                        Some(n) => {
                            let started = std::time::Instant::now();
                            crate::session::ddl::run_nested(|| {
                                // PreventInTransactionBlock (VACUUM, not ANALYZE alone).
                                if let NodeEnum::VacuumStmt(v) = n
                                    && v.is_vacuumcmd
                                {
                                    crate::session::ddl::prevent_in_block("VACUUM")?;
                                }
                                crate::session::ddl::execute(ctx, n, &text)
                            })?;
                            sql_fn_pgss(ctx, f, &text, 0, started);
                        }
                        None => {}
                    }
                    Ok(None)
                })();
                r.map_err(|mut e| {
                    if !e.stacked {
                        e.position = e.position.map(|p| p + off as u32);
                    }
                    e
                })
            });
            if let Some(c) = &resynced {
                caller.notices.borrow_mut().extend(c.notices.borrow_mut().drain(..));
            }
            if !again.get() {
                break r;
            }
        };
        if let Some(rows) = r? {
            result = Some(rows);
        }
    }
    match result {
        Some(rows) => Ok(rows),
        None => sql_result(caller, f, last),
    }
}

/// auto_explain's line for a statement of SQL function `f` that ran `plan` over `args`:
/// the function's source as the query text, its arguments as the parameters.
#[allow(clippy::too_many_arguments)]
fn sql_fn_explain(
    ctx: &ExecCtx,
    f: &Function,
    a: &crate::ext::auto_explain::Run,
    plan: &Arc<Plan>,
    rtes: usize,
    args: &[Value],
    instr: Option<&crate::exec::Instr>,
    started: std::time::Instant,
) {
    let secs = started.elapsed().as_secs_f64();
    if a.message(secs * 1000.0, "", "", &[]).is_none() {
        return;
    }
    let text = crate::sql::explain::explain(plan, rtes, &a.opts, ctx, &[], instr, 0.0, secs);
    let params: Vec<Option<String>> = args
        .iter()
        .zip(&f.args)
        .map(|(v, (_, t))| match v {
            Value::Null => None,
            v => Some(crate::types::text::format_value(v, t, ctx.fmt())),
        })
        .collect();
    if let Some(m) = a.message(secs * 1000.0, &text, &f.body, &params) {
        crate::ext::auto_explain::emit_nested(ctx, a.level, &m);
    }
}

/// pg_stat_statements: a statement of SQL function `f` ran (its parameters are `$n`, by
/// name too).
fn sql_fn_pgss(ctx: &ExecCtx, f: &Function, text: &str, rows: u64, started: std::time::Instant) {
    if ctx.sess.cluster.statements().is_none() {
        return;
    }
    let vars: Vec<(String, i32)> = f
        .args
        .iter()
        .enumerate()
        .filter_map(|(i, (n, _))| Some((n.clone()?, i as i32 + 1)))
        .collect();
    crate::ext::pg_stat_statements::nested(ctx.sess, text, &vars, rows, started.elapsed());
}

/// CALL in a SQL function's body: its arguments evaluated over the function's parameters,
/// then the procedure run with them (as constants).
fn sql_fn_call(
    ctx: &ExecCtx,
    f: &Function,
    c: &pg_query::protobuf::CallStmt,
    consts: &[Expr],
    args: &[Value],
) -> Result<()> {
    use pg_query::protobuf as pb;
    let Some(fc) = c.funccall.as_deref() else {
        return Ok(());
    };
    let mut texts = Vec::with_capacity(fc.args.len());
    for a in &fc.args {
        let e = match a.node.as_ref() {
            Some(NodeEnum::NamedArgExpr(na)) => na.arg.as_deref().unwrap_or(a),
            _ => a,
        };
        texts.push(crate::sql::binder::ast::deparse_expr(e)?);
    }
    let (vals, types): (Vec<Value>, Vec<DataType>) = if texts.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let one = Function {
            body: format!("SELECT {}", texts.join(", ")),
            ..f.clone()
        };
        let (plan, cols, _) = body_locked(ctx, |b| crate::sql::scs::quietly(|| b.bind_user_body(&one, consts)))?;
        let rows = ctx.routine_command(|| ctx.with_outer(Rc::new(args.to_vec()), || collect(&plan, ctx, None)))?;
        (
            rows.into_iter().next().unwrap_or_default(),
            cols.into_iter().map(|c| c.ty).collect(),
        )
    };
    // The call over parameters $1 … $n holding them.
    let mut call = c.clone();
    if let Some(fc) = call.funccall.as_deref_mut() {
        for (i, a) in fc.args.iter_mut().enumerate() {
            let param = pb::Node {
                node: Some(NodeEnum::ParamRef(pb::ParamRef {
                    number: i as i32 + 1,
                    location: -1,
                })),
            };
            match a.node.as_mut() {
                Some(NodeEnum::NamedArgExpr(na)) => na.arg = Some(Box::new(param)),
                _ => *a = param,
            }
        }
    }
    let child = ctx.child(&vals);
    let (p, exprs) = crate::session::bind_call_typed(&child, &call, &types)?;
    let modes: Vec<char> = p.all_params().into_iter().map(|x| x.2).collect();
    let values = exprs
        .iter()
        .enumerate()
        .map(|(i, e)| match modes.get(i) {
            Some('o' | 't') => Ok(Value::Null),
            _ => crate::sql::expr::eval(e, &[], &child),
        })
        .collect::<Result<Vec<_>>>()?;
    let r = call_procedure(&child, &p, values, true);
    ctx.notices.borrow_mut().extend(child.notices.borrow_mut().drain(..));
    r.map(|_| ())
}

/// The composite type SQL function `f` returns: its OUT parameters', or the declared one.
fn result_row(f: &Function) -> Option<DataType> {
    match &f.ret {
        _ if f.out_cols.len() > 1 => {
            let mut ty = DataType::row(f.out_cols.clone());
            if let DataType::Row(r) = &mut ty {
                Arc::make_mut(r).domains = Some(f.out_domains.clone().into());
            }
            Some(ty)
        }
        DataType::Row(_) if f.out_cols.is_empty() => Some(f.ret.clone()),
        _ => None,
    }
}

/// Whether `cols`, a final statement's, are one column with the whole row `ret` as its value.
fn returns_whole(ret: &DataType, cols: &[OutCol]) -> bool {
    let (DataType::Row(r), [c]) = (ret, cols) else {
        return false;
    };
    matches!(c.ty, DataType::Row(_) | DataType::Record) && !matches!(&r.fields[..], [(_, t)] if c.ty.same_base(t))
}

/// The final statement of SQL function `f` with its columns coerced to the result's
/// (check_sql_fn_retval, which has let them pass), checked against its domains. A whole row
/// converts when it is returned.
fn sql_result_plan(b: &mut Binder, f: &Function, plan: Arc<Plan>, cols: Vec<OutCol>) -> Result<(Arc<Plan>, Vec<OutCol>)> {
    let want: Vec<DataType> = match result_row(f) {
        Some(ret) if returns_whole(&ret, &cols) => return Ok((plan, cols)),
        Some(DataType::Row(r)) => r.fields.iter().map(|(_, t)| t.clone()).collect(),
        _ => match f.out_cols.first() {
            Some((_, t)) => vec![t.clone()],
            None => vec![f.ret.clone()],
        },
    };
    if matches!(want[..], [DataType::Void | DataType::Record]) || want.len() != cols.len() {
        return Ok((plan, cols));
    }
    let mut exprs = Vec::with_capacity(cols.len());
    for (i, (c, t)) in cols.iter().zip(&want).enumerate() {
        let e = b.coerce_assign(Expr::Col(i, c.ty.clone()), t, &c.name)?;
        exprs.push(b.result_domain(f, i, cols.len(), e)?);
    }
    if exprs.iter().all(|e| matches!(e, Expr::Col(..))) {
        return Ok((plan, cols));
    }
    let cols = cols.into_iter().zip(want).map(|(c, t)| OutCol { ty: t, ..c }).collect();
    Ok((Arc::new(Plan::Project { input: plan, exprs }), cols))
}

/// A SQL function's result from its final statement's rows (`sql_result_plan`), shaped like
/// `call_function`'s: an empty row for a NULL composite.
fn sql_result(
    ctx: &ExecCtx,
    f: &Function,
    (mut rows, cols): (Vec<Row>, Vec<OutCol>),
) -> Result<Vec<Row>> {
    if !f.returns_set {
        rows.truncate(1);
    }
    if f.ret == DataType::Void {
        return Ok(if f.returns_set { rows } else { vec![vec![Value::Null]] });
    }
    let ret = result_row(f);
    if rows.is_empty() && !f.returns_set {
        return Ok(vec![if ret.is_some() { Vec::new() } else { vec![Value::Null] }]);
    }
    if let Some(ret) = &ret
        && returns_whole(ret, &cols)
    {
        // The whole row as one composite column: its fields are the result's.
        let domains = if cols[0].ty == *ret { None } else { Binder::new(ctx, Vec::new()).composite_coerce(ret)? };
        return rows
            .into_iter()
            .map(|r| {
                let v = r.into_iter().next().unwrap_or(Value::Null);
                let v = crate::types::cast::cast_value(v, &cols[0].ty, ret, ctx.fmt(), false)?;
                if let Some(d) = &domains {
                    d.check(&v, ctx)?;
                }
                Ok(match v {
                    Value::Record(fields) => fields.to_vec(),
                    _ => Vec::new(),
                })
            })
            .collect();
    }
    if f.ret == DataType::Record
        && f.out_cols.is_empty()
        && !matches!(&cols[..], [c] if matches!(c.ty, DataType::Row(_) | DataType::Record))
    {
        // RECORD of no known columns: each row one value.
        return Ok(rows.into_iter().map(|r| vec![Value::Record(Arc::new(r))]).collect());
    }
    Ok(rows)
}

/// The row type of the final statement of `f`, a SQL function returning RECORD that runs when
/// called: PostgreSQL's record carries it (its fields' names), here the call's type does. None
/// when it can't be known before the call. `bodies`: those being bound around it.
pub(crate) fn sql_record_type(ctx: &ExecCtx, f: &Function, bodies: &[u32]) -> Option<DataType> {
    let said = ctx.notices.borrow().len();
    let ty = with_config(ctx, f, |ctx, f| {
        let _d = DefinerGuard::enter(ctx, f);
        let resynced = (ctx.path_stale() || ctx.names_stale()).then(|| ctx.resynced());
        let ctx = resynced.as_ref().unwrap_or(ctx);
        crate::sql::scs::quietly(|| {
            let stmts = crate::sql::parse::parse_body(f)?;
            let Some(last) = stmts.iter().rfind(|s| s.stmt.is_some()) else {
                return Ok(None);
            };
            let one = Function {
                body: crate::sql::parse::stmt_text(&f.body, last).trim_end_matches(';').to_string(),
                body_at: crate::sql::parse::stmt_offset(&f.body, last),
                ..f.clone()
            };
            let args: Vec<Expr> = f.args.iter().enumerate().map(|(i, (_, t))| Expr::Outer(1, i, t.clone())).collect();
            let mut b = Binder::new(ctx, Vec::new());
            b.sql_fn_statement = true;
            b.skip_procs = true;
            b.bodies = bodies.to_vec();
            let (_, cols) = b.bind_sql_fn_statement(&one, &args)?;
            Ok(match &cols[..] {
                [] => None,
                // (A row as one value: without domains, by which `coldef_fn_body` tells it from
                // a query's columns.)
                [OutCol { ty: DataType::Row(r), .. }] => Some(match r.oid {
                    0 => DataType::row(r.fields.clone()),
                    _ => cols[0].ty.clone(),
                }),
                [c] if c.ty == DataType::Record => None,
                _ => Some(record_type(&cols)),
            })
        })
    });
    ctx.notices.borrow_mut().truncate(said);
    ty.ok().flatten()
}

/// Run a procedure (CALL) with `args` for all its parameters (those for OUT parameters are
/// ignored). Returns the output parameters' values, when it has any. `atomic`: transaction
/// control isn't allowed.
pub fn call_procedure(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    atomic: bool,
) -> Result<Option<Row>> {
    ctx.in_function(false, || {
        with_config(ctx, f, |ctx, f| {
            if f.language == "plpgsql" {
                mark_loaded(ctx);
            }
            call_procedure_in(ctx, f, args, atomic)
        })
    })
}

fn call_procedure_in(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    atomic: bool,
) -> Result<Option<Row>> {
    let inputs: Vec<Value> = args
        .into_iter()
        .zip(f.all_params())
        .filter(|(_, p)| matches!(p.2, 'i' | 'b' | 'v'))
        .map(|(v, _)| v)
        .collect();
    if f.language == "plpgsql" {
        let rows = call_routine(ctx, f, inputs, atomic, None)?;
        return Ok((!f.out_cols.is_empty()).then(|| rows.into_iter().next().unwrap_or_default()));
    }
    // SQL: the body, bound over the arguments (an empty one does nothing).
    if crate::sql::parse::parse_body_quiet(f).is_ok_and(|s| s.is_empty()) {
        return Ok((!f.out_cols.is_empty()).then(|| vec![Value::Null; f.out_cols.len()]));
    }
    if crate::sql::parse::body_runs_by_statement(f) {
        let mut fx = f.clone();
        fx.ret = if f.out_cols.is_empty() {
            DataType::Void
        } else {
            f.ret.clone()
        };
        let rows = call_sql(ctx, &fx, inputs)?;
        return Ok((!f.out_cols.is_empty()).then(|| match rows.into_iter().next() {
            Some(r) if !r.is_empty() => r,
            _ => vec![Value::Null; f.out_cols.len()],
        }));
    }
    // (Bound, locked and checked as its owner too, in the owner's search path.)
    let _d = DefinerGuard::enter(ctx, f);
    let caller = ctx;
    let resynced = (f.security_definer && caller.path_stale()).then(|| caller.resynced());
    let ctx = resynced.as_ref().unwrap_or(caller);
    let frame = crate::sql::binder::sql_fn_frame(f, crate::error::SqlFnAt::Statement(1));
    let r = ctx.sess.framed(frame, |_| {
        let consts: Vec<Expr> = inputs
            .into_iter()
            .zip(&f.args)
            .map(|(v, (_, t))| Expr::Const(v, t.clone()))
            .collect();
        let (plan, cols, _) = body_locked(ctx, |b| b.bind_user_body(f, &consts))?;
        let values: Vec<Value> = consts
            .iter()
            .map(|e| match e {
                Expr::Const(v, _) => v.clone(),
                _ => Value::Null,
            })
            .collect();
        let started = std::time::Instant::now();
        let rows = ctx.routine_command(|| ctx.with_outer(Rc::new(values), || collect(&plan, ctx, None)))?;
        sql_fn_pgss(ctx, f, f.body.trim().trim_end_matches(';').trim_end(), rows.len() as u64, started);
        if f.out_cols.is_empty() {
            return Ok(None);
        }
        let row = rows
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![Value::Null; f.out_cols.len()]);
        let mut out = Vec::with_capacity(row.len());
        for ((v, c), (_, ty)) in row.into_iter().zip(&cols).zip(&f.out_cols) {
            out.push(crate::types::cast::cast_value(
                v,
                &c.ty,
                ty,
                ctx.fmt(),
                false,
            )?);
        }
        Ok(Some(out))
    });
    if let Some(c) = &resynced {
        caller.notices.borrow_mut().extend(c.notices.borrow_mut().drain(..));
    }
    r
}

fn call_routine(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    atomic: bool,
    coll: Option<&str>,
) -> Result<Vec<Row>> {
    if f.ret == DataType::Trigger || is_event_trigger_type(&f.ret) {
        return Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            "trigger functions can only be called as triggers",
        )
        .context(format!(
            "compilation of PL/pgSQL function \"{}\" near line 1",
            f.name
        )));
    }
    let _g = DepthGuard::enter()?;
    let _d = DefinerGuard::enter(ctx, f);
    let func = func::compiled(ctx, f, func::Called { trigger: 0, coll })?;
    ctx.sess.framed(
        Frame::Pl {
            sig: func.sig.clone(),
            at: PlAt::Function,
        },
        |frame| run_routine(ctx, f, args, atomic, coll, &func, frame),
    )
}

fn run_routine(
    ctx: &ExecCtx,
    f: &Function,
    args: Vec<Value>,
    atomic: bool,
    coll: Option<&str>,
    func: &Arc<PlFn>,
    frame: usize,
) -> Result<Vec<Row>> {
    let mut it = Interp::new(ctx, func, &f.name, f.ret.clone(), f.returns_set);
    it.fn_coll = coll.map(str::to_string);
    it.frame = frame;
    it.fn_oid = f.oid;
    it.atomic = atomic;
    it.read_only = f.volatility != 'v';
    it.labels.push((f.name.clone(), 0, 0));
    // Parameters of a domain type keep checking what is assigned to them.
    let domain = |d: Option<u32>| -> Result<_> {
        match d {
            Some(d) => Binder::new(ctx, Vec::new()).domain_coerce(d),
            None => Ok(None),
        }
    };
    // (So does one of a composite type whose fields are of domains: `Binder::composite_coerce`.
    // No binder is made where no composite type has such a field.)
    let fields = |ty: &DataType| -> Result<_> {
        if !matches!(ty, DataType::Row(_) | DataType::Array(_)) || ctx.with_catalog(|c| c.no_field_domains()) {
            return Ok(None);
        }
        Binder::new(ctx, Vec::new()).composite_coerce(ty)
    };
    let mut in_slots = Vec::new();
    for (i, ((name, ty), v)) in f.args.iter().zip(args).enumerate() {
        // (An anonymous row for a `record` parameter: a record of its shape, as when it is assigned.)
        let shape = matches!(ty, DataType::Row(r) if r.oid == 0);
        let assigned = shape && !v.is_null();
        let slot = it.push_var(name.as_deref().unwrap_or(""), if shape { DataType::Record } else { ty.clone() }, v);
        if assigned {
            it.vars[slot].ty = ty.clone();
        }
        it.vars[slot].domain = match domain(f.arg_domain(i))? {
            Some(d) => Some(d),
            None => fields(ty)?,
        };
        in_slots.push(slot);
    }
    for (i, (name, ty)) in f.out_cols.iter().enumerate() {
        let slot = match f
            .args
            .iter()
            .position(|(n, _)| n.as_deref() == Some(name.as_str()))
        {
            Some(i) => i,
            // (NULL until something is assigned: a composite one as a whole.)
            None => it.push_var(name, ty.clone(), Value::Null),
        };
        if it.vars[slot].domain.is_none() {
            it.vars[slot].domain = match domain(f.out_domains.get(i).copied().flatten())? {
                Some(d) => Some(d),
                None => fields(ty)?,
            };
        }
        it.out_slots.push(slot);
    }
    // `$n`: the n-th parameter, IN or OUT.
    if f.modes.is_empty() {
        it.dollar = in_slots.clone();
    } else {
        let (mut ins, mut outs) = (in_slots.iter(), it.out_slots.clone().into_iter());
        for m in &f.modes {
            let s = match m {
                'o' | 't' => outs.next(),
                'b' => {
                    let s = ins.next().copied();
                    outs.next();
                    s
                }
                _ => ins.next().copied(),
            };
            it.dollar.extend(s);
        }
    }
    if f.out_cols.is_empty() {
        it.ret_domain = f.ret_domain;
        it.ret_check = domain(f.ret_domain)?;
    }
    it.found = it.push_var("found", DataType::Bool, Value::Bool(false));
    let flow = it.block(&func.block).map_err(internal_pos)?;
    ctx.sess.set_frame(frame, PlAt::Function);
    if f.returns_set {
        return Ok(std::mem::take(&mut it.result));
    }
    if !it.out_slots.is_empty() {
        return Ok(vec![
            it.out_slots
                .iter()
                .map(|&s| it.vars[s].value.clone())
                .collect(),
        ]);
    }
    if f.ret == DataType::Void {
        return Ok(vec![vec![Value::Text(std::sync::Arc::from(""))]]);
    }
    if !matches!(flow, Flow::Return) {
        return Err(Error::new(
            "2F005",
            "control reached end of function without RETURN",
        ));
    }
    let mut v = it.ret_val.take().unwrap_or(Value::Null);
    if let Some(from) = it.ret_ty.take()
        && !v.is_null()
        && (from != f.ret.without_typmod() || matches!(&f.ret, DataType::Row(r) if r.oid == 0))
        && !f.ret.is_polymorphic()
    {
        ctx.sess.set_frame(
            frame,
            PlAt::Text(None, "while casting return value to function's return type"),
        );
        if let (DataType::Row(want), DataType::Row(got)) = (&f.ret, &from) {
            // convert_tuples_by_position: the same types, column by column.
            let mismatch = |detail: String| {
                Error::new(
                    code::DATATYPE_MISMATCH,
                    "returned record type does not match expected record type",
                )
                .detail(detail)
            };
            if let Some(detail) = row_mismatch(ctx, want, got) {
                return Err(mismatch(detail));
            }
            if got.oid == 0 && got.domains.is_none() {
                it.check_result_fields(&v)?;
            }
        } else if !matches!(f.ret, DataType::Row(_)) {
            // Function results have no typmod.
            v = exec_cast_value(v, &from, &f.ret.without_typmod(), ctx)?;
        }
    }
    if let Some(d) = f.ret_domain
        && let Some(dc) = Binder::new(ctx, Vec::new()).domain_coerce(d)?
    {
        ctx.sess.set_frame(
            frame,
            PlAt::Text(None, "while casting return value to function's return type"),
        );
        dc.check(&v, ctx)?;
    }
    Ok(vec![match (&f.ret, v) {
        (DataType::Row(fields), Value::Record(items)) if items.len() == fields.len() => {
            items.to_vec()
        }
        // (A NULL composite: an empty row, as from a SQL function.)
        (DataType::Row(_), Value::Null) => Vec::new(),
        (_, v) => vec![v],
    }])
}

/// Whether a value whose type isn't known is one of `ty` as a column holds it, with its modifier. Where several
/// types have the same kind of value (text, an enum, cidr), it is one that `ty`'s input would have made.
fn fits_type(v: &Value, ty: &DataType, fmt: &crate::types::text::FormatCtx) -> bool {
    use crate::types::{cast, text};
    use DataType as T;
    let same = |a: &Value, b: &Value| {
        std::mem::discriminant(a) == std::mem::discriminant(b) && text::format_value(a, ty, fmt) == text::format_value(b, ty, fmt)
    };
    match (v, ty) {
        (Value::Null, _) => return true,
        // (An array of a type that isn't fixed says it is of text.)
        (Value::Array(a), T::Array(e)) => {
            return (a.elem == T::Text || a.elem.without_typmod() == e.without_typmod()) && a.items.iter().all(|x| fits_type(x, e, fmt));
        }
        (Value::Array(_), _) | (_, T::Array(_)) => return false,
        (Value::Range(r), T::Range(t)) => return r.lower.iter().chain(&r.upper).all(|x| fits_type(x, &t.subtype, fmt)),
        (Value::Multirange(m), T::Multirange(t)) => {
            return m.iter().all(|r| r.lower.iter().chain(&r.upper).all(|x| fits_type(x, &t.subtype, fmt)));
        }
        (Value::Range(_) | Value::Multirange(_), _) | (_, T::Range(_) | T::Multirange(_)) => return false,
        (Value::Geo(_), _) => return cast::value_type(v) == *ty,
        (Value::Record(r), T::Row(t)) => {
            return r.len() == t.fields.len() && r.iter().zip(t.fields.iter()).all(|(x, (_, t))| fits_type(x, t, fmt));
        }
        (Value::Record(_), _) | (_, T::Row(_)) => return false,
        _ => {}
    }
    let base = ty.without_typmod();
    let natural = cast::value_type(v);
    let known = natural.without_typmod() == base && !matches!(v, Value::Ext(..));
    let read = |v: &Value| text::parse_value(&text::format_value(v, ty, fmt), &base, fmt).is_ok_and(|p| same(v, &p));
    (known || read(v)) && (ty.typmod() < 0 || cast::cast_value(v.clone(), &base, ty, fmt, false).is_ok_and(|c| same(v, &c)))
}

/// `exec_cast_value`: an assignment cast, or else output as text and input as the type.
fn exec_cast_value(v: Value, from: &DataType, to: &DataType, ctx: &ExecCtx) -> Result<Value> {
    use crate::types::cast::{CastContext, cast_context, cast_value};
    // A made cast (assignment or implicit) converts by its function (get_cast_hashentry's
    // coerce_to_target_type).
    if ctx.with_catalog(|cat| cat.casts.values().any(|c| c.source == from.oid() && c.target == to.oid() && c.context != 'e')) {
        let mut b = Binder::new(ctx, Vec::new());
        let e = b.coerce_assign(Expr::Const(v, from.clone()), to, "")?;
        b.check_perms()?;
        return eval(&e, &[], ctx);
    }
    let fmt = ctx.fmt();
    if matches!(
        cast_context(from, to),
        Some(CastContext::Implicit | CastContext::Assignment)
    ) {
        return cast_value(v, from, to, fmt, false);
    }
    // (CoerceViaIO into the type without its modifier, then the length coercion: 5 is five seconds
    // for an interval day, none of them days.)
    let base = to.without_typmod();
    let s = crate::types::text::format_value(&v, from, fmt);
    let v = crate::types::text::parse_value(&s, &base, fmt)?;
    // (A base type's modifier isn't part of its equality.)
    if base == *to && base.catalog_typmod() == to.catalog_typmod() { Ok(v) } else { cast_value(v, &base, to, fmt, false) }
}

/// A statement's kind as CONTEXT lines name it (`plpgsql_stmt_typename`).
fn stmt_kind(k: &StmtKind) -> &'static str {
    match k {
        StmtKind::Assign { .. } => "assignment",
        StmtKind::If { .. } => "IF",
        StmtKind::Case { .. } => "CASE",
        StmtKind::Loop { .. } => "LOOP",
        StmtKind::While { .. } => "WHILE",
        StmtKind::ForInt { .. } => "FOR with integer loop variable",
        StmtKind::ForQuery {
            query: QuerySrc::Static(_),
            ..
        } => "FOR over SELECT rows",
        StmtKind::ForQuery {
            query: QuerySrc::Dynamic(..),
            ..
        } => "FOR over EXECUTE statement",
        StmtKind::ForCursor { .. } => "FOR over cursor",
        StmtKind::ForEach { .. } => "FOREACH over array",
        StmtKind::Exit { exit: true, .. } => "EXIT",
        StmtKind::Exit { exit: false, .. } => "CONTINUE",
        StmtKind::Return(_) => "RETURN",
        StmtKind::ReturnNext(_) => "RETURN NEXT",
        StmtKind::ReturnQuery(_) => "RETURN QUERY",
        StmtKind::Raise(_) => "RAISE",
        StmtKind::Assert { .. } => "ASSERT",
        StmtKind::Sql { sql, .. } if sql.text.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("do")) => "DO",
        StmtKind::Sql { .. } => "SQL statement",
        StmtKind::Perform(_) => "PERFORM",
        StmtKind::Execute { .. } => "EXECUTE",
        StmtKind::GetDiag { stacked: true, .. } => "GET STACKED DIAGNOSTICS",
        StmtKind::GetDiag { stacked: false, .. } => "GET DIAGNOSTICS",
        StmtKind::Block(_) => "statement block",
        StmtKind::Open { .. } => "OPEN",
        StmtKind::Fetch { is_move: true, .. } => "MOVE",
        StmtKind::Fetch { is_move: false, .. } => "FETCH",
        StmtKind::Close(_) => "CLOSE",
        StmtKind::Null => "NULL",
        StmtKind::EndTxn { commit: true, .. } => "COMMIT",
        StmtKind::EndTxn { commit: false, .. } => "ROLLBACK",
        StmtKind::Call(_) => "CALL",
        StmtKind::Unsupported(_) => "unsupported statement",
    }
}

/// Trigger call data.
pub struct TriggerCall<'t> {
    pub oid: u32,
    pub name: &'t str,
    /// BEFORE / AFTER / INSTEAD OF
    pub when: &'t str,
    /// ROW / STATEMENT
    pub level: &'t str,
    /// INSERT / UPDATE / DELETE / TRUNCATE
    pub op: &'t str,
    pub table: &'t Table,
    pub schema: &'t str,
    pub args: &'t [String],
    pub new: Option<Row>,
    pub old: Option<Row>,
}

thread_local! {
    /// How many trigger functions are running (pg_trigger_depth).
    static TRIGGER_DEPTH: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// pg_trigger_depth(): the nesting level of triggers running now (0 outside any).
pub fn trigger_depth() -> i32 {
    TRIGGER_DEPTH.with(|d| d.get())
}

/// A trigger function runs until this drops.
pub(crate) struct TriggerDepth;

impl TriggerDepth {
    pub(crate) fn enter() -> TriggerDepth {
        TRIGGER_DEPTH.with(|d| d.set(d.get() + 1));
        TriggerDepth
    }
}

impl Drop for TriggerDepth {
    fn drop(&mut self) {
        TRIGGER_DEPTH.with(|d| d.set(d.get() - 1));
    }
}

/// Run a trigger function. Returns the row it returned (`None` for NULL).
pub fn call_trigger(ctx: &ExecCtx, f: &Function, t: TriggerCall) -> Result<Option<Row>> {
    mark_loaded(ctx);
    let _depth = TriggerDepth::enter();
    let own = ctx.enrs.borrow().clone();
    ctx.in_function(f.volatility != 'v', || {
        // (SPI_register_trigger_data: this function's, which `in_function` keeps from every other.)
        *ctx.enrs.borrow_mut() = own;
        with_config(ctx, f, |ctx, f| call_trigger_in(ctx, f, t))
    })
}

fn call_trigger_in(ctx: &ExecCtx, f: &Function, t: TriggerCall) -> Result<Option<Row>> {
    let _g = DepthGuard::enter()?;
    let _d = DefinerGuard::enter(ctx, f);
    let func = func::compiled(ctx, f, func::Called { trigger: t.oid, coll: None })?;
    ctx.sess.framed(
        Frame::Pl {
            sig: func.sig.clone(),
            at: PlAt::Function,
        },
        |frame| run_trigger(ctx, f, t, &func, frame),
    )
}

fn run_trigger(
    ctx: &ExecCtx,
    f: &Function,
    t: TriggerCall,
    func: &Arc<PlFn>,
    frame: usize,
) -> Result<Option<Row>> {
    let mut it = Interp::new(ctx, func, &f.name, DataType::Trigger, false);
    it.frame = frame;
    it.fn_oid = f.oid;
    it.read_only = f.volatility != 'v';
    it.labels.push((f.name.clone(), 0, 0));
    // NEW and OLD are of the table's own row type, which has no column that was dropped: a stored row
    // has a place for it, which goes here and comes back when the trigger has returned.
    let live: Vec<usize> = t.table.live_columns().map(|(i, _)| i).collect();
    let row_ty = match ctx.catalog().row_type_of(t.table.oid) {
        Some(DataType::Row(r)) if r.fields.len() == live.len() => DataType::Row(r),
        _ => table_row_type(t.table),
    };
    let width = t.table.columns.len();
    let stored = if live.len() < width { t.new.clone().or_else(|| t.old.clone()) } else { None };
    let rec = |r: Option<Row>| match r {
        Some(r) if live.len() < width => Value::Record(Arc::new(live.iter().map(|&i| r.get(i).cloned().unwrap_or(Value::Null)).collect())),
        Some(r) => Value::Record(Arc::new(r)),
        None => Value::Null,
    };
    // NEW / OLD always have the table's row type; the one that doesn't apply is NULL.
    it.push_var("new", row_ty.clone(), rec(t.new));
    it.push_var("old", row_ty.clone(), rec(t.old));
    it.push_var("tg_name", DataType::Name, text(t.name));
    it.push_var("tg_when", DataType::Text, text(t.when));
    it.push_var("tg_level", DataType::Text, text(t.level));
    it.push_var("tg_op", DataType::Text, text(t.op));
    it.push_var("tg_relid", DataType::Oid, Value::Oid(t.table.oid));
    it.push_var("tg_relname", DataType::Name, text(&t.table.name));
    it.push_var("tg_table_name", DataType::Name, text(&t.table.name));
    it.push_var("tg_table_schema", DataType::Name, text(t.schema));
    it.push_var("tg_nargs", DataType::Int4, Value::Int4(t.args.len() as i32));
    // TG_ARGV is indexed from 0; NULL when the trigger has no arguments.
    let argv = if t.args.is_empty() {
        Value::Null
    } else {
        let mut a = ArrayValue::from_vec(DataType::Text, t.args.iter().map(|a| text(a)).collect());
        a.dims = vec![(t.args.len(), 0)];
        Value::Array(Arc::new(a))
    };
    it.push_var("tg_argv", DataType::array_of(DataType::Text), argv);
    it.found = it.push_var("found", DataType::Bool, Value::Bool(false));
    let flow = it.block(&func.block).map_err(internal_pos)?;
    ctx.sess.set_frame(frame, PlAt::Function);
    if !matches!(flow, Flow::Return) {
        return Err(Error::new(
            "2F005",
            "control reached end of trigger procedure without RETURN",
        ));
    }
    ctx.sess
        .set_frame(frame, PlAt::Text(None, "during function exit"));
    let ret_ty = it.ret_ty.take();
    match it.ret_val.take() {
        // (A statement's trigger returns nothing, whatever it says.)
        _ if t.level != "ROW" => Ok(None),
        None | Some(Value::Null) => Ok(None),
        Some(Value::Record(r)) => {
            let n = live.len();
            let columns = it.ret_width.unwrap_or(r.len());
            // convert_tuples_by_position: the table's types, column by column. A row of others would be stored as it is.
            if let (DataType::Row(want), Some(DataType::Row(got))) = (&row_ty, &ret_ty)
                && let Some(detail) = row_mismatch(ctx, want, got)
            {
                return Err(Error::new(
                    code::DATATYPE_MISMATCH,
                    "returned row structure does not match the structure of the triggering table",
                )
                .detail(detail));
            }
            if columns != n {
                return Err(Error::new(
                    code::DATATYPE_MISMATCH,
                    "returned row structure does not match the structure of the triggering table",
                )
                .detail(format!(
                    "Number of returned columns ({}) does not match expected column count ({n}).",
                    columns
                )));
            }
            // A record that isn't of a named type: `record` says nothing of its fields, and one that does may not
            // say which are of a domain. So its values must be such as the columns have.
            if !matches!(&ret_ty, Some(DataType::Row(got)) if got.oid != 0)
                && let DataType::Row(want) = &row_ty
            {
                for (i, (v, (name, ty))) in r.iter().zip(want.fields.iter()).enumerate() {
                    if !fits_type(v, ty, ctx.fmt()) {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "returned row structure does not match the structure of the triggering table",
                        )
                        .detail(format!(
                            "Returned type {} does not match expected type {} in column \"{name}\" (position {}).",
                            crate::types::cast::value_type(v).display(),
                            ty.display(),
                            i + 1
                        )));
                    }
                }
                it.check_fields(&row_ty, &Value::Record(r.clone()))?;
            }
            if n == width {
                return Ok(Some(r.to_vec()));
            }
            let mut row = stored.unwrap_or_else(|| vec![Value::Null; width]);
            row.resize(width, Value::Null);
            for (&i, v) in live.iter().zip(r.iter()) {
                row[i] = v.clone();
            }
            Ok(Some(row))
        }
        Some(_) => Err(Error::new(
            code::DATATYPE_MISMATCH,
            "returned row structure does not match the structure of the triggering table",
        )),
    }
}

fn text(s: &str) -> Value {
    Value::Text(Arc::from(s))
}

/// Whether a type is `event_trigger` (an event trigger function's return type).
pub fn is_event_trigger_type(t: &DataType) -> bool {
    matches!(t, DataType::Base(b) if b.oid == 3838)
}

/// Run an event trigger function for `event` (TG_EVENT) of a command with tag `tag`
/// (TG_TAG).
pub fn call_event_trigger(ctx: &ExecCtx, f: &Function, event: &str, tag: &str) -> Result<()> {
    mark_loaded(ctx);
    let _depth = TriggerDepth::enter();
    let _own = crate::exec::NoTransitions::enter(ctx);
    with_config(ctx, f, |ctx, f| {
        let _g = DepthGuard::enter()?;
        let _d = DefinerGuard::enter(ctx, f);
        let func = func::compiled(ctx, f, func::Called::default())?;
        ctx.sess.framed(
            Frame::Pl {
                sig: func.sig.clone(),
                at: PlAt::Function,
            },
            |frame| {
                let mut it = Interp::new(ctx, &func, &f.name, f.ret.clone(), false);
                it.frame = frame;
                it.fn_oid = f.oid;
                it.read_only = f.volatility != 'v';
                it.labels.push((f.name.clone(), 0, 0));
                it.push_var("tg_event", DataType::Text, text(event));
                it.push_var("tg_tag", DataType::Text, text(tag));
                it.found = it.push_var("found", DataType::Bool, Value::Bool(false));
                it.block(&func.block).map_err(internal_pos)?;
                ctx.sess.set_frame(frame, PlAt::Function);
                Ok(())
            },
        )
    })
}

pub fn table_row_type(t: &Table) -> DataType {
    DataType::row(
        t.live_columns()
            .map(|(_, c)| (c.name.clone(), c.ty.clone()))
            .collect(),
    )
}

/// A bound expression or statement.
enum Compiled {
    Query {
        plan: Arc<Plan>,
        cols: Vec<OutCol>,
        /// A FROM-less SELECT: its expressions, evaluated directly.
        simple: Option<Vec<Expr>>,
        /// Coercions of the result columns to the requested types.
        coerce: Option<Vec<Expr>>,
        select: bool,
        /// Privileges it needs, checked each run (the plan is cached across callers).
        perms: Arc<crate::sql::binder::perms::Perms>,
        /// A simple expression (`exec_simple_check_plan`): one value, no FROM, no subqueries;
        /// it runs without SPI.
        simple_expr: bool,
        /// An UPDATE of pg_depend: the plan is `depend_update_query`'s, its rows applied by
        /// `apply_depend_update` (the derived catalog has no heap to update).
        depend_update: bool,
        /// It reads variables (plpgsql's `paramnos`): SPI plans it with their values
        /// (custom plans) unless it is a simple expression.
        uses_vars: bool,
    },
    Utility(Box<Node>),
}

impl Compiled {
    fn perms(&self) -> &crate::sql::binder::perms::Perms {
        static NONE: std::sync::LazyLock<crate::sql::binder::perms::Perms> = std::sync::LazyLock::new(Default::default);
        match self {
            Compiled::Query { perms, .. } => perms,
            Compiled::Utility(_) => &NONE,
        }
    }
}

#[derive(Debug)]
enum Flow {
    Normal,
    Exit(Option<String>),
    Continue(Option<String>),
    Return,
}

struct Var {
    name: String,
    ty: DataType,
    value: Value,
    constant: bool,
    not_null: bool,
    /// Declared `record`: takes the shape of whatever is assigned to it.
    dynamic: bool,
    /// Declared with a domain: the constraints its values must meet.
    domain: Option<Arc<crate::sql::expr::DomainCoerce>>,
    /// Its collation, when not its type's.
    coll: Option<String>,
}

impl Var {
    fn declared_domain(&self) -> Option<u32> {
        self.domain.as_ref().filter(|d| d.fields.is_empty()).map(|d| d.oid)
    }
}

/// Where an assignment goes: a variable, or a field of one.
struct Place {
    slot: usize,
    field: Option<usize>,
    ty: DataType,
}

/// What an expression's value is for, as far as binding it goes.
#[derive(Clone, Copy, Debug, Hash)]
enum To<'t> {
    /// The value as it is.
    Own,
    /// A variable or field of this type takes it (a PL/pgSQL assignment).
    Whole(&'t DataType),
    /// A part of what `slot` (its field `field`) holds takes it, which gives that anew, of its type
    /// `ty` (transformPLAssignStmt). The part is what `sql`, an `AssignTarget`'s, has after its
    /// first `names` names. `pad`: the length of the statement before the expression.
    Part { slot: usize, field: Option<usize>, ty: &'t DataType, names: usize, sql: &'t str, pad: usize },
}

impl To<'_> {
    /// `e`, or the statement `e` when `stmt`, as it is bound. An assignment to a part has its
    /// expression where the statement does, behind as much as `AssignTarget::sql` has before its
    /// target: positions in both are the statement's, `PART_PREFIX` on.
    fn sql(self, e: &PlExpr, stmt: bool) -> String {
        match self {
            _ if stmt => e.text.clone(),
            To::Part { pad, .. } => format!("{:<1$}{2}", "SELECT", parse::PART_PREFIX.len() + pad, e.text),
            _ => format!("SELECT {}", e.text),
        }
    }
}

/// What a routine's statements' names and formatting depend on besides the caller's
/// context: the session's settings (their generation), the catalog's version and the
/// current role (schemas the role may not use are left out of the path), and whether FORCE ROW
/// LEVEL SECURITY binds it.
fn sync_key(ctx: &ExecCtx) -> SyncKey {
    let cat = ctx.txn.borrow().catalog();
    (
        ctx.sess.settings.borrow().generation(),
        cat.version,
        ctx.sess.current_role(&cat),
        ctx.sess.rls_unforced.get(),
    )
}

type SyncKey = (u64, u64, u32, bool);

/// The context a routine's statements run in (`Interp::cx`): its caller's, or one seeing the
/// session's search path and settings as a statement of the routine changed them.
#[derive(Clone)]
enum Cx<'c, 'a> {
    Caller(&'c ExecCtx<'a>),
    Resynced(Rc<ExecCtx<'c>>),
}

impl<'c> std::ops::Deref for Cx<'c, '_> {
    type Target = ExecCtx<'c>;
    fn deref(&self) -> &ExecCtx<'c> {
        match self {
            Cx::Caller(c) => c,
            Cx::Resynced(c) => c,
        }
    }
}

struct Interp<'c, 'a> {
    /// The caller's context. Statements run in `cx()`, which is this one until the session's
    /// search path or settings change under the routine (`resync`).
    ctx: &'c ExecCtx<'a>,
    /// Set once they changed: a context seeing them.
    resynced: RefCell<Option<Rc<ExecCtx<'c>>>>,
    /// What `resync` last saw (`sync_key`); None before the routine's first statement.
    synced: Cell<Option<SyncKey>>,
    /// What it runs, compiled.
    func: Arc<PlFn>,
    /// A DO block's statements' plan counters (its plans live for its run).
    do_plans: RefCell<HashMap<(u32, u64, usize), crate::session::state::PlPlans>>,
    /// This call's generic plans by expression, with the fingerprint of what they were
    /// planned under (`plan_fingerprint`): a loop's statements look theirs up here, not by
    /// formatting `compile_generic`'s key each time.
    memo: RefCell<HashMap<usize, (u64, Rc<Compiled>)>>,
    fn_name: String,
    /// The routine's OID (PG_ROUTINE_OID); 0 for a DO block.
    fn_oid: u32,
    /// The call's input collation (`fn_input_collation`): the collation of the collatable
    /// variables declared without one.
    fn_coll: Option<String>,
    /// Its frame in the session's frame stack (where it is, for CONTEXT lines).
    frame: usize,
    vars: Vec<Var>,
    /// Visible variables, innermost last: (name, slot).
    scope: Vec<(String, usize)>,
    /// Labels of blocks and integer loops (and the function's name, for its parameters): (label, scope length when
    /// opened, index in `blocks` of the first block inside it). A label names the variables
    /// declared directly in it.
    labels: Vec<(String, usize, usize)>,
    /// Scope lengths where the blocks (and labelled integer loops) being run were opened, outermost first.
    blocks: Vec<usize>,
    found: usize,
    row_count: u64,
    out_slots: Vec<usize>,
    /// The parameters' slots in declaration order (`$n` as an assignment target).
    dollar: Vec<usize>,
    ret: DataType,
    /// The domain the function returns, checked on each RETURN NEXT.
    ret_domain: Option<u32>,
    ret_check: Option<Arc<crate::sql::expr::DomainCoerce>>,
    returns_set: bool,
    result: Vec<Row>,
    /// The query string the last EXECUTE ran, and its USING values.
    last_sql: Option<String>,
    last_using: Vec<(Value, DataType)>,
    ret_val: Option<Value>,
    /// The type RETURN's value has, when it still needs the cast to the return type.
    ret_ty: Option<DataType>,
    /// Whether a trigger assigned NULL to its NEW and its OLD.
    emptied: [bool; 2],
    /// How many columns the row had that a trigger assigned to its NEW and its OLD, where the table has another
    /// number: such a row can't be returned.
    misshapen: [Option<usize>; 2],
    ret_width: Option<usize>,
    /// Errors being handled (innermost last), for RAISE; and GET STACKED DIAGNOSTICS.
    errors: Vec<Error>,
    savepoints: usize,
    /// Transaction control (COMMIT / ROLLBACK) isn't allowed: a function, or a CALL / DO
    /// inside a transaction block.
    atomic: bool,
    /// A non-volatile function (`readonly_func`): its statements must be read only.
    read_only: bool,
    /// Bound cursor variables (by slot): query, parameters, [NO] SCROLL.
    cursor_defs: HashMap<usize, (PlExpr, Vec<(String, DataType, Option<u32>)>, Option<bool>)>,
}

impl Drop for Interp<'_, '_> {
    fn drop(&mut self) {
        self.flush_resynced();
    }
}

impl<'c, 'a> Interp<'c, 'a> {
    /// The context the routine's next statement binds and runs in (see `resync`).
    fn cx(&self) -> Cx<'c, 'a> {
        match &*self.resynced.borrow() {
            Some(c) => Cx::Resynced(c.clone()),
            None => Cx::Caller(self.ctx),
        }
    }

    /// Before a statement or expression is bound or run: when the session's settings or the
    /// catalog changed since the last one (a SET, `set_config`, a nested call's SET LOCAL,
    /// a subtransaction rolled back), make sure it resolves names through the search path
    /// as it is now, as plancache revalidates a cached plan whose search_path no longer
    /// matches, and formats values under the settings as they are now.
    fn resync(&self) {
        let key = sync_key(self.ctx);
        let last = self.synced.get();
        if last == Some(key) {
            return;
        }
        self.synced.set(Some(key));
        // (A context's names, what reg* input and constants resolve through, are those of
        // the catalog it was made with: DDL an earlier statement ran, an EXECUTE'd RENAME,
        // leaves them behind, as plancache invalidates plans on it.)
        let fresh = |c: &ExecCtx| {
            c.fmt().names.as_ref().and_then(|n| n.catalog_version()).is_none_or(|v| v == key.1)
        };
        // The routine's first statement: its caller's context is good unless the session
        // changed under it (a SET clause, a SECURITY DEFINER's role, set_config earlier in
        // the calling statement).
        if last.is_none() && !self.ctx.path_unsure() && fresh(self.ctx) {
            return;
        }
        let path = self.ctx.session_path();
        // (Only the catalog changed: the context is good while the path is the same and its
        // names see the catalog.)
        if last.is_some_and(|l| (l.0, l.2) == (key.0, key.2)) && path == self.cx().search_path && fresh(&self.cx()) {
            return;
        }
        let next = if key.0 == self.ctx.fmt().settings && path == self.ctx.search_path && fresh(self.ctx) {
            None
        } else {
            Some(Rc::new(self.ctx.resynced()))
        };
        self.flush_resynced();
        *self.resynced.borrow_mut() = next;
    }

    /// Move the notices queued in the resynced context to the caller's.
    fn flush_resynced(&self) {
        if let Some(c) = &*self.resynced.borrow() {
            self.ctx
                .notices
                .borrow_mut()
                .extend(c.notices.borrow_mut().drain(..));
        }
    }

    fn new(
        ctx: &'c ExecCtx<'a>,
        func: &Arc<PlFn>,
        fn_name: &str,
        ret: DataType,
        returns_set: bool,
    ) -> Self {
        Interp {
            ctx,
            resynced: RefCell::new(None),
            synced: Cell::new(None),
            func: func.clone(),
            do_plans: RefCell::new(HashMap::new()),
            memo: RefCell::new(HashMap::new()),
            fn_name: fn_name.to_string(),
            fn_oid: 0,
            fn_coll: None,
            frame: usize::MAX,
            vars: Vec::new(),
            scope: Vec::new(),
            labels: Vec::new(),
            blocks: Vec::new(),
            found: 0,
            row_count: 0,
            out_slots: Vec::new(),
            dollar: Vec::new(),
            ret,
            ret_domain: None,
            ret_check: None,
            returns_set,
            result: Vec::new(),
            last_sql: None,
            last_using: Vec::new(),
            ret_val: None,
            ret_ty: None,
            emptied: [false; 2],
            misshapen: [None; 2],
            ret_width: None,
            errors: Vec::new(),
            savepoints: 0,
            atomic: true,
            read_only: false,
            cursor_defs: HashMap::new(),
        }
    }

    fn push_var(&mut self, name: &str, ty: DataType, value: Value) -> usize {
        let slot = self.vars.len();
        let dynamic = ty == DataType::Record;
        let coll = self.fn_coll.clone().filter(|_| ty.collatable());
        self.vars.push(Var {
            name: name.to_string(),
            ty,
            value,
            constant: false,
            not_null: false,
            dynamic,
            domain: None,
            coll,
        });
        self.scope.push((name.to_string(), slot));
        slot
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scope
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, s)| *s)
    }

    /// The variable `text` is when it is nothing else, its label's name before it or not.
    fn whole_variable(&self, text: &str) -> Option<usize> {
        let names = parse::variable_names(text)?;
        self.resolve(&names).filter(|(_, used)| *used == names.len()).map(|(slot, _)| slot)
    }

    /// instantiate_empty_record_variable: a composite variable that is NULL as a whole becomes a row of
    /// NULLs. RETURN NEXT does so to the variable it returns.
    fn instantiate(&mut self, slot: usize) -> Result<()> {
        let var = &mut self.vars[slot];
        if !var.value.is_null() {
            return Ok(());
        }
        match &var.ty {
            DataType::Row(f) => var.value = Value::Record(Arc::new(vec![Value::Null; f.len()])),
            DataType::Record => {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("record \"{}\" is not assigned yet", var.name),
                )
                .detail("The tuple structure of a not-yet-assigned record is indeterminate."));
            }
            _ => {}
        }
        Ok(())
    }

    /// The scope entries a label names.
    fn labeled(&self, start: usize, inner: usize) -> &[(String, usize)] {
        let end = self.blocks.get(inner).copied().unwrap_or(self.scope.len());
        &self.scope[start..end.max(start)]
    }

    fn label_lookup(&self, label: &str, name: &str) -> Option<usize> {
        let (_, start, inner) = self.labels.iter().rev().find(|(l, _, _)| l == label)?;
        self.labeled(*start, *inner)
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| *s)
    }

    fn set_found(&mut self, v: bool) {
        self.vars[self.found].value = Value::Bool(v);
    }

    // ── binding ──

    /// The variables as the binder sees them: one argument per slot, named if visible, with
    /// their other visible names (`ALIAS FOR`), and what two names are (plpgsql_ns_lookup, as
    /// `resolve`): innermost block first, there a composite variable of the first name before the
    /// block's label.
    fn signature(&self) -> Signature {
        let mut sig: Vec<(Option<String>, DataType)> =
            self.vars.iter().map(|v| (None, v.ty.clone())).collect();
        let mut aliases = Vec::new();
        let mut seen = HashSet::new();
        for (name, slot) in self.scope.iter().rev() {
            if !name.is_empty() && seen.insert(name.as_str()) {
                if sig[*slot].0.is_none() {
                    sig[*slot].0 = Some(name.clone());
                } else {
                    aliases.push((name.clone(), *slot));
                }
            }
        }
        let composite = |s: usize| matches!(self.vars[s].ty, DataType::Row(_) | DataType::Record);
        let mut records: Vec<(String, usize)> = Vec::new();
        let (mut hidden, mut first) = (HashSet::new(), HashSet::new());
        for (name, slot) in self.scope.iter().rev() {
            if !composite(*slot) {
                hidden.insert(name.as_str());
            } else if first.insert(name.as_str()) && hidden.contains(name.as_str()) {
                records.push((name.clone(), *slot));
            }
        }
        let mut quals = Vec::new();
        for (label, start, inner) in self.labels.iter().rev() {
            if self.scope[*start..].iter().any(|(n, s)| n == label && composite(*s)) {
                continue;
            }
            for (name, slot) in self.labeled(*start, *inner) {
                if !quals
                    .iter()
                    .any(|(l, n, _): &(String, String, usize)| l == label && n == name)
                {
                    quals.push((label.clone(), name.clone(), *slot));
                }
            }
        }
        (sig, quals, aliases, records)
    }

    fn binder<'x>(&self, cx: &'x ExecCtx<'c>) -> Binder<'x, 'c> {
        let (sig, quals, aliases, records) = self.signature();
        let mut b = Binder::new(cx, Vec::new()).of_trigger();
        let lvl = &mut b.levels[0];
        lvl.fn_args = Some(sig);
        lvl.pl_vars = self.vars.iter().map(|v| (v.coll.clone(), v.declared_domain())).collect();
        lvl.fn_name = self.fn_name.clone();
        lvl.fn_quals = quals;
        lvl.fn_aliases = aliases;
        lvl.fn_records = records;
        lvl.barrier = true;
        lvl.var_conflict = Some(self.func.conflict);
        b.fn_levels.push(0);
        b
    }

    /// `e` as SPI plans it to run now (GetCachedPlan): its generic plan, or a custom plan
    /// with the variables' current values as constants. A simple expression and one that
    /// reads no variable always take the generic plan.
    fn compile(
        &self,
        e: &PlExpr,
        stmt: bool,
        to: To,
    ) -> Result<Rc<Compiled>> {
        // GetCachedPlan: its relations are locked, then the plan is looked at again.
        loop {
            let (c, custom) = self.compile_plan(e, stmt, to)?;
            if let Compiled::Query { perms, .. } = &*c
                && !crate::sql::binder::perms::lock(perms, &self.cx())?
            {
                // (An execution counts one plan, the one it runs: `Session::planned_again`.)
                if let Some(cost) = custom {
                    self.with_plans(e.id, |p| (p.custom, p.custom_cost) = (p.custom - 1, cost));
                }
                continue;
            }
            return Ok(c);
        }
    }

    /// The plan to run `e` by; with the custom plans' cost before it, if it was counted as one.
    fn compile_plan(
        &self,
        e: &PlExpr,
        stmt: bool,
        to: To,
    ) -> Result<(Rc<Compiled>, Option<f64>)> {
        let c = self.compile_generic(e, stmt, to)?;
        let Compiled::Query {
            plan,
            simple_expr: false,
            uses_vars: true,
            ..
        } = &*c
        else {
            return Ok((c, None));
        };
        if !self.custom_plan(e.id, plan)? {
            return Ok((c, None));
        }
        let count = |cost: f64| {
            self.with_plans(e.id, |p| {
                p.custom += 1;
                let before = p.custom_cost;
                p.custom_cost += cost;
                before
            })
        };
        // A custom plan known to be the generic one (`value_free_vars`): that, counted and
        // costed as the custom plan it is.
        let generic = Arc::downgrade(plan);
        let known = self.with_plans(e.id, |p| match &p.custom_generic {
            Some((g, slots)) if g.ptr_eq(&generic) => Some(slots.clone()),
            _ => None,
        });
        if let Some(Some(slots)) = &known
            && slots.iter().all(|&i| self.vars.get(i).is_some_and(|v| !v.value.is_null()))
        {
            let cost = self.plan_cost(plan, true);
            // (Debug builds: the first custom plan run so is that plan. Not every one: a
            // session's first calls would bind each twice.)
            #[cfg(debug_assertions)]
            if self.with_plans(e.id, |p| p.custom) == 1 {
                let text = self.lexed(e.id, &to.sql(e, stmt))?;
                if let Compiled::Query { plan: own, .. } = self.bind_text_as(&text, to, true, true, self.func.pinned(e.id, &self.cx()))? {
                    assert!(self.same_as_generic(&own, plan), "custom plan of {:?}", e.text);
                }
            }
            let before = count(cost);
            return Ok((c, Some(before)));
        }
        let text = self.lexed(e.id, &to.sql(e, stmt))?;
        let custom = self.bind_text_as(&text, to, true, true, self.func.pinned(e.id, &self.cx()))?;
        let mut before = None;
        if let Compiled::Query { plan: own, .. } = &custom {
            before = Some(count(self.plan_cost(own, true)));
            if known.is_none() {
                let slots = (stmt && self.same_as_generic(own, plan)).then(|| self.value_free_vars(&text, &c)).flatten();
                self.with_plans(e.id, |p| p.custom_generic = Some((generic, slots)));
            }
        }
        Ok((Rc::new(custom), before))
    }

    /// Whether custom plan `own` is generic plan `generic` with the variables' current values
    /// put in (the same plan and estimates).
    fn same_as_generic(&self, own: &Plan, generic: &Plan) -> bool {
        let mut g = format!("{generic:?}");
        for (i, v) in self.vars.iter().enumerate() {
            if v.coll.is_some() || v.value.is_null() {
                continue;
            }
            let var = format!("{:?}", Expr::Outer(1, i, v.ty.clone()));
            g = g.replace(&var, &format!("{:?}", Expr::Const(v.value.clone(), v.ty.clone())));
        }
        g == format!("{own:?}")
    }

    /// The variables statement `text` (bound as `c`) reads, when no value of theirs can
    /// change its plan (`litplan::candidates`, over the statement with each variable a
    /// parameter): None when one may, or when a name could be a column too.
    fn value_free_vars(&self, text: &str, c: &Compiled) -> Option<Vec<usize>> {
        let Compiled::Query { perms, .. } = c else { return None };
        let [rel] = &perms.rels[..] else { return None };
        let cat = self.cx().catalog();
        let table = crate::session::litplan::plain_table(&cat, rel.oid, self.cx().sess)?;
        let mut stmt = *crate::sql::parse::parse(text).ok()?.into_iter().next()?.stmt?;
        let (sig, _, aliases, _) = self.signature();
        let slot = |name: &str| {
            sig.iter().position(|(n, _)| n.as_deref() == Some(name)).or_else(|| aliases.iter().find(|(n, _)| n == name).map(|(_, i)| *i))
        };
        let (mut slots, mut ok) = (Vec::new(), true);
        crate::sql::nodewalk::node(&mut stmt, &mut |n| match &n.node {
            Some(NodeEnum::SubLink(_)) => ok = false,
            Some(NodeEnum::FuncCall(f)) if f.over.is_some() => ok = false,
            Some(NodeEnum::ParamRef(_)) => ok = false,
            Some(NodeEnum::ColumnRef(r)) => {
                let names: Vec<&str> = r
                    .fields
                    .iter()
                    .filter_map(|f| match &f.node {
                        Some(NodeEnum::String(s)) => Some(s.sval.as_str()),
                        _ => None,
                    })
                    .collect();
                let column = |c: &str| table.columns.iter().any(|col| !col.dropped && col.name == c);
                match names[..] {
                    [name] if names.len() == r.fields.len() => match (slot(name), column(name)) {
                        (Some(i), false) => {
                            let location = r.location;
                            n.node = Some(NodeEnum::ParamRef(pg_query::protobuf::ParamRef { number: i as i32 + 1, location }));
                            slots.push(i);
                        }
                        (None, true) => {}
                        _ => ok = false,
                    },
                    // (`t.col`, a column of the table: a variable `t.x` isn't read here.)
                    [q, col] if q == table.name && column(col) && slot(q).is_none() => {}
                    _ => ok = false,
                }
            }
            _ => {}
        });
        let cands = crate::session::litplan::candidates(&stmt, &cat, std::slice::from_ref(&table))?;
        let free = slots.iter().all(|&i| cands.contains(&crate::session::litplan::Slot::Param(i as i32 + 1)));
        (ok && free && !slots.is_empty()).then_some(slots)
    }

    /// choose_custom_plan for statement `id`, whose generic plan is `generic`.
    fn custom_plan(&self, id: usize, generic: &Arc<Plan>) -> Result<bool> {
        match self.cx().sess.settings.borrow().get_str("plan_cache_mode") {
            Some("force_generic_plan") => return Ok(false),
            Some("force_custom_plan") => return Ok(true),
            _ => {}
        }
        let (custom, avg, known) = self.with_plans(id, |p| {
            let known = p
                .generic_cost
                .as_ref()
                .filter(|(g, _)| std::ptr::eq(g.as_ptr(), Arc::as_ptr(generic)))
                .map(|(_, c)| *c);
            (p.custom, p.custom_cost / p.custom.max(1) as f64, known)
        });
        if custom < 5 {
            return Ok(true);
        }
        let cost = match known {
            Some(c) => c,
            None => {
                let c = self.plan_cost(generic, false);
                self.with_plans(id, |p| p.generic_cost = Some((Arc::downgrade(generic), c)));
                c
            }
        };
        Ok(cost >= avg)
    }

    /// The counters of statement `id`'s plan source (a function's are the session's; the
    /// session keeps at most 4,096).
    fn with_plans<R>(&self, id: usize, f: impl FnOnce(&mut crate::session::state::PlPlans) -> R) -> R {
        let key = (self.fn_oid, self.func.body_hash, id);
        let mut map = if self.fn_oid == 0 {
            self.do_plans.borrow_mut()
        } else {
            self.cx().sess.pl_plans.borrow_mut()
        };
        if map.len() >= 4096 && !map.contains_key(&key) {
            map.clear();
        }
        f(map.entry(key).or_default())
    }

    /// cached_plan_cost of `plan` run with the variables' current values.
    fn plan_cost(&self, plan: &Arc<Plan>, custom: bool) -> f64 {
        let values: Vec<Value> = self.vars.iter().map(|v| v.value.clone()).collect();
        let cx = self.cx();
        cx.with_outer(Rc::new(values), || Ok(crate::session::plan_cost_estimate(&cx, plan, 0, custom)))
            .unwrap_or_default()
    }

    /// Bind `e` (an expression, or a statement when `stmt`), coercing result columns to
    /// `targets` when given: its generic plan, cached (`PLANS`).
    fn compile_generic(
        &self,
        e: &PlExpr,
        stmt: bool,
        to: To,
    ) -> Result<Rc<Compiled>> {
        self.resync();
        // (The parts of `key` below that can change during a call; the others are the call's
        // or fixed by where the expression is in the body.)
        let pinned = self.func.pinned(e.id, &self.cx());
        let fp = self.plan_fingerprint(e.id, stmt, to, pinned.as_deref());
        // (A function's expressions by its oid across calls: its body and options are the
        // catalog version's, which the fingerprint has. A DO block's for its run.)
        let shared = (self.fn_oid != 0).then(|| (self.cx().sess.db.instance, self.fn_oid, e.id));
        // (Nor while the statement's snapshot doesn't read every index: a plan kept from one
        // that does would read nothing through an index this one can't, and one made now
        // would leave an index out where later snapshots can use it. Plans here are the
        // thread's, any session's.)
        if !crate::sql::paths::every_index_readable(self.ctx) {
            return Ok(self.compile_generic_keyed(e, stmt, to, false, pinned)?.0);
        }
        let hit = match shared {
            Some(k) => FN_PLANS.with(|m| m.borrow().get(&k).filter(|(f, _)| *f == fp).map(|(_, c)| c.clone())),
            None => self.memo.borrow().get(&e.id).filter(|(f, _)| *f == fp).map(|(_, c)| c.clone()),
        };
        if let Some(c) = hit {
            return Ok(c);
        }
        let first = pinned.is_none();
        let (c, pinned) = self.compile_generic_keyed(e, stmt, to, true, pinned)?;
        // (Its dates are known now.)
        let fp = if first && pinned.is_some() { self.plan_fingerprint(e.id, stmt, to, pinned.as_deref()) } else { fp };
        match shared {
            Some(k) => FN_PLANS.with(|m| {
                let mut m = m.borrow_mut();
                if m.len() > 4096 {
                    m.clear();
                }
                m.insert(k, (fp, c.clone()));
            }),
            None => {
                self.memo.borrow_mut().insert(e.id, (fp, c.clone()));
            }
        }
        Ok(c)
    }

    /// What `compile_generic`'s plan for expression `id` depends on that may change while a
    /// call runs: the settings, catalog and role (`sync_key`), the search path, the
    /// variables' types and collations, transition tables, the scanner's setting; and what its
    /// dates said (the plans are the thread's, any session's).
    fn plan_fingerprint(&self, id: usize, stmt: bool, to: To, pinned: Option<&Pinned>) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sync_key(self.ctx).hash(&mut h);
        self.cx().search_path.hash(&mut h);
        (id, stmt, to).hash(&mut h);
        // (One function can be compiled under several settings, a trigger function for each trigger.)
        (self.func.conflict as u8).hash(&mut h);
        for v in &self.vars {
            (&v.ty, &v.coll, v.declared_domain()).hash(&mut h);
            if let DataType::Row(row) = &v.ty {
                row.domains.hash(&mut h);
            }
        }
        for e in self.ctx.enrs.borrow().iter() {
            (&e.name, &e.cols).hash(&mut h);
        }
        if self.fn_name == "inline_code_block" {
            crate::sql::scs::opts().standard_strings.hash(&mut h);
        }
        if let Some(p) = pinned {
            p.key().hash(&mut h);
        }
        h.finish()
    }

    /// `pinned`: what its dates said when it was analysed. None: it is analysed now, or has none; given back with the
    /// plan where it has.
    fn compile_generic_keyed(
        &self,
        e: &PlExpr,
        stmt: bool,
        to: To,
        keep: bool,
        pinned: Option<Arc<Pinned>>,
    ) -> Result<(Rc<Compiled>, Option<Arc<Pinned>>)> {
        let (sig, quals, aliases, records) = self.signature();
        let cat = self.cx().catalog();
        // Row-level security binds policies for the current role into plans.
        let row_security = self.cx().sess.settings.borrow().get_raw("row_security");
        // Transition tables bind as relations, so their shapes are part of the plan.
        let enrs: Vec<(String, Vec<(String, DataType)>)> = self
            .ctx
            .enrs
            .borrow()
            .iter()
            .map(|e| (e.name.clone(), e.cols.clone()))
            .collect();
        let pl_vars: Vec<_> = self.vars.iter().map(|v| (&v.coll, v.declared_domain())).collect();
        let key = format!(
            "{}#{:?}#{:?}#{}#{}#{}#{:?}#{:?}#{:?}#{:?}#{}#{:?}#{:?}#{:?}#{}",
            self.func.body_key,
            // (A DO block's expressions are scanned under the setting it runs with: see
            // `lexed`.)
            (self.fn_name == "inline_code_block").then(|| crate::sql::scs::opts().standard_strings),
            self.func.conflict,
            e.id,
            // (Not the database's address: one opened later may take it.)
            self.cx().sess.db.instance,
            cat.version,
            self.cx().search_path,
            sig,
            (quals, aliases, records),
            to,
            self.cx().current_user(),
            row_security,
            enrs,
            pl_vars,
            self.cx().sess.rls_unforced.get()
        );
        // (One of a statement with dates is kept under what they say. So what is found without that has none, and
        // is any session's, whatever its DateStyle.)
        let keyed = |p: Option<&Pinned>| p.map_or_else(|| key.clone(), |p| format!("{key}#{}", p.key()));
        if keep && let Some(c) = PLANS.with(|p| p.borrow().get(&keyed(pinned.as_deref())).cloned()) {
            return Ok((c, pinned));
        }
        let text = self.lexed(e.id, &to.sql(e, stmt))?;
        let first = pinned.is_none();
        let of = pinned.unwrap_or_default();
        let c = Rc::new(self.bind_text(&text, to, true, of.clone())?);
        let pinned = of.any().then_some(of);
        if first && let Some(p) = &pinned {
            if let Compiled::Query { perms, .. } = &*c {
                p.analysed(&self.cx().catalog(), perms);
            }
            self.func.pin(e.id, p.clone());
        }
        if !keep {
            return Ok((c, pinned));
        }
        let key = keyed(pinned.as_deref());
        PLANS.with(|p| {
            let mut p = p.borrow_mut();
            if p.len() > 1024 {
                p.clear();
            }
            p.insert(key, c.clone());
        });
        Ok((c, pinned))
    }

    /// `text` (expression or statement `id` of the body) as first scanned here
    /// (`SessionState::pl_lexed`), its scanner warnings reported then.
    fn lexed(&self, id: usize, text: &str) -> Result<Arc<str>> {
        // (Per function, as Postgres compiles each: another function with the same body
        // first ran under another setting.)
        let key = (self.fn_name != "inline_code_block").then(|| {
            format!("{}#{}#{}#{id}#{text}", self.cx().sess.db.instance, self.fn_oid, self.func.body_key)
        });
        if let Some(t) = key
            .as_ref()
            .and_then(|k| self.cx().sess.pl_lexed.borrow().get(k).cloned())
        {
            return Ok(t);
        }
        let r = crate::sql::parse::parse_live(text);
        for w in crate::sql::scs::take_warnings() {
            self.cx().notice(w);
        }
        let t: Arc<str> = Arc::from(&*r?.0);
        if let Some(k) = key {
            let cx = self.cx();
            let mut l = cx.sess.pl_lexed.borrow_mut();
            if l.len() > 4096 {
                l.clear();
            }
            l.insert(k, t.clone());
        }
        Ok(t)
    }

    /// Bind `text` (standard literals: see `lexed`).
    fn bind_text(
        &self,
        text: &str,
        to: To,
        with_vars: bool,
        pinned: Arc<Pinned>,
    ) -> Result<Compiled> {
        self.bind_text_as(text, to, with_vars, false, Some(pinned))
    }

    /// `bind_text`; `consts`: the variables are their current values, as constants (a
    /// custom plan).
    fn bind_text_as(
        &self,
        text: &str,
        to: To,
        with_vars: bool,
        consts: bool,
        pinned: Option<Arc<Pinned>>,
    ) -> Result<Compiled> {
        let stmts = crate::sql::parse::parse(text)?;
        if stmts.len() != 1 {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement",
            ));
        }
        let node = stmts.into_iter().next().unwrap().stmt.unwrap();
        let cx = self.cx();
        let mut b = if with_vars {
            self.binder(&cx)
        } else {
            Binder::new(&cx, Vec::new()).of_trigger()
        };
        b.pinned = pinned;
        if consts {
            let lvl = &mut b.levels[0];
            lvl.params = self
                .vars
                .iter()
                .map(|v| {
                    let c = Expr::Const(v.value.clone(), v.ty.clone());
                    // (A Const with the variable's collation, as the Param it replaces.)
                    let c = match &v.coll {
                        Some(coll) if v.ty.collatable() => Expr::Collate(
                            Box::new(c),
                            coll.clone(),
                            crate::sql::binder::IMPLICIT_COLLATE,
                        ),
                        _ => c,
                    };
                    // A substituted value still has the variable's declared
                    // domain. Assignment has already checked its constraints.
                    match &v.domain {
                        Some(d) if d.fields.is_empty() => Expr::CoerceToDomain(
                            Box::new(c),
                            Arc::new(crate::sql::binder::domain_tag(d)),
                        ),
                        _ => c,
                    }
                })
                .collect();
            lvl.inline_args = true;
        }
        bind_node(&mut b, *node, to)
    }

    /// Run a bound query with the current variable values.
    fn run(&mut self, c: &Compiled) -> Result<(Vec<Row>, u64)> {
        self.run_plan(c, None)
    }

    /// _SPI_execute_plan's and SPI_cursor_open's check of a non-volatile function's command,
    /// right before it runs.
    fn check_read_only(&self, c: &Compiled) -> Result<()> {
        if !self.read_only {
            return Ok(());
        }
        let tag = match c {
            Compiled::Query { perms, .. } => perms.not_read_only().map(std::borrow::Cow::Borrowed),
            Compiled::Utility(n) => n
                .node
                .as_ref()
                .filter(|n| !matches!(n, NodeEnum::TransactionStmt(_)) && !client_copy(n))
                .map(crate::session::cmdtag::command_tag),
        };
        tag.map_or(Ok(()), |t| Err(crate::session::cmdtag::not_allowed(&t)))
    }

    /// Run `c`, or `plan` in its place (a variant of its plan).
    fn run_plan(&mut self, c: &Compiled, plan: Option<&Arc<Plan>>) -> Result<(Vec<Row>, u64)> {
        let Compiled::Query {
            plan: own,
            simple,
            coerce,
            perms,
            depend_update,
            simple_expr,
            ..
        } = c
        else {
            unreachable!()
        };
        let plan = plan.unwrap_or(own);
        let mut simple = if std::ptr::eq(plan.as_ref(), own.as_ref()) {
            simple
        } else {
            &None
        };
        self.check_read_only(c)?;
        crate::sql::binder::perms::check(perms, &self.cx())?;
        let values: Vec<Value> = self.vars.iter().map(|v| v.value.clone()).collect();
        let cx = self.cx();
        let child = cx.child(&[]);
        // auto_explain.log_nested_statements: the plan of a query run through SPI. Only an
        // expression PostgreSQL evaluates as a simple one skips the executor: a statement
        // (PERFORM, a SQL statement) runs through SPI whatever its form, and so does an
        // expression with a sub-select; the engine's FROM-less form then runs as a Result.
        let ae = if crate::log::logs_nested() {
            let statement = cx.sess.frames.borrow().iter().rev().find_map(|f| match f {
                crate::error::Frame::Query { kind, .. } => Some(*kind == "SQL statement"),
                _ => None,
            });
            (simple.is_none() || !*simple_expr || statement == Some(true))
                .then(|| crate::ext::auto_explain::start(&cx.sess.settings.borrow(), true))
                .flatten()
        } else {
            None
        };
        let projected;
        let plan = match simple {
            Some(exprs) if ae.is_some() => {
                projected = Arc::new(Plan::Project { input: Arc::new(Plan::One), exprs: exprs.clone() });
                simple = &None;
                &projected
            }
            _ => plan,
        };
        let ae_instr = ae.as_ref().filter(|a| a.opts.analyze).map(|_| {
            let i = Rc::new(crate::exec::Instr::default());
            *child.instr.borrow_mut() = Some(i.clone());
            i
        });
        let ae_start = std::time::Instant::now();
        let r = child.routine_command(|| child.with_outer(Rc::new(values), || {
            let rows = match simple {
                Some(exprs) => vec![
                    exprs
                        .iter()
                        .map(|e| eval(e, &[], &child))
                        .collect::<Result<Row>>()?,
                ],
                None => collect(plan, &child, None)?,
            };
            match coerce {
                Some(cs) => rows
                    .into_iter()
                    .map(|r| {
                        cs.iter()
                            .map(|e| eval(e, &r, &child))
                            .collect::<Result<Row>>()
                    })
                    .collect(),
                None => Ok(rows),
            }
        }));
        if let Some(a) = ae.as_ref().filter(|_| r.is_ok()) {
            let secs = ae_start.elapsed().as_secs_f64();
            if ae_instr.is_some() {
                *child.instr.borrow_mut() = None;
            }
            if a.message(secs * 1000.0, "", "", &[]).is_some() {
                let text = crate::sql::explain::explain(plan, 0, &a.opts, &child, &[], ae_instr.as_deref(), 0.0, secs);
                // (The query's text: the innermost SPI frame's.)
                let query = cx.sess.frames.borrow().iter().rev().find_map(|f| match f {
                    crate::error::Frame::Query { text, .. } => Some(text.clone()),
                    _ => None,
                });
                if let Some(m) = a.message(secs * 1000.0, &text, query.as_deref().unwrap_or(""), &[]) {
                    crate::ext::auto_explain::emit_nested(&child, a.level, &m);
                }
            }
        }
        self.cx()
            .notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        let rows = r?;
        if *depend_update {
            let n = crate::session::ddl::apply_depend_update(&self.cx(), &rows)?;
            return Ok((Vec::new(), n));
        }
        Ok((rows, child.processed.get()))
    }

    /// Run `f` as a query PL/pgSQL hands to SPI: errors in it say which (`kind`, `text`).
    /// `shift`: from a position in the text bound to one in `text`.
    fn spi<T>(
        &mut self,
        kind: &'static str,
        text: &str,
        shift: isize,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let sess = self.cx().sess;
        let cleanup = self.cx().temp_cleanup.clone();
        sess.framed(
            Frame::Query {
                kind,
                text: text.to_string(),
                shift,
            },
            |_| cleanup.statement(|| f(self)),
        )
    }

    /// exec_init_tuple_store: a set of records of no known columns (a call in a select list) has
    /// nowhere to go.
    fn can_store(&self) -> Result<()> {
        if self.ret == DataType::Record && self.out_slots.is_empty() {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "materialize mode required, but it is not allowed in this context"));
        }
        Ok(())
    }

    /// An untyped record was compared by base types only. Still check
    /// the values against the result fields' domain constraints.
    fn check_result_fields(&self, v: &Value) -> Result<()> {
        self.check_fields(&self.ret, v)
    }

    fn check_fields(&self, ty: &DataType, v: &Value) -> Result<()> {
        let cx = self.cx();
        if !matches!(ty, DataType::Row(_)) || cx.with_catalog(|c| c.no_field_domains()) {
            return Ok(());
        }
        match Binder::new(&cx, Vec::new()).composite_coerce(ty)? {
            Some(dc) => dc.check(v, &cx),
            None => Ok(()),
        }
    }

    /// Evaluate an expression to one value (converted to `target` when given: a DEFAULT's, a
    /// condition's, a RETURN's value has the expression's own type and is converted once it is
    /// there, exec_cast_value).
    fn eval(&mut self, e: &PlExpr, target: Option<&DataType>) -> Result<(Value, DataType)> {
        let (v, from) = self.eval_as(e, To::Own, "PL/pgSQL expression", &e.text)?;
        let v = v.unwrap_or(Value::Null);
        match target {
            Some(ty) => Ok((self.cast(v, &from, ty)?, ty.clone())),
            None => Ok((v, from)),
        }
    }

    /// An expression's one value and its type, errors in it quoting `shown` as a `kind`: while it
    /// is prepared, and while it runs unless it is a simple expression (evaluated without SPI).
    fn eval_as(&mut self, e: &PlExpr, to: To, kind: &'static str, shown: &str) -> Result<(Option<Value>, DataType)> {
        // `shown` ends with the expression.
        let shift = match to {
            To::Part { .. } => -(parse::PART_PREFIX.len() as isize),
            _ => shown.len() as isize - e.text.len() as isize - 7,
        };
        let of_query = |mut err: Error| {
            err.context = Some(format!("query: {shown}").into());
            err
        };
        let c = self.spi(kind, shown, shift, |me| me.compile(e, false, to))?;
        let Compiled::Query { cols, simple_expr, .. } = &*c else {
            return Err(of_query(Error::new(code::SYNTAX_ERROR, "query did not return data")));
        };
        if cols.len() != 1 {
            return Err(of_query(Error::new(code::SYNTAX_ERROR, format!("query returned {} columns", cols.len()))));
        }
        let (rows, _) = if *simple_expr { self.run(&c)? } else { self.spi(kind, shown, shift, |me| me.run(&c))? };
        if rows.len() > 1 {
            return Err(of_query(Error::new(code::CARDINALITY_VIOLATION, "query returned more than one row")));
        }
        Ok((rows.into_iter().next().and_then(|r| r.into_iter().next()), cols[0].ty.clone()))
    }

    /// `x := <expression>`.
    fn assign(&mut self, target: &parse::AssignTarget, e: &PlExpr, shown: &str) -> Result<()> {
        const KIND: &str = "PL/pgSQL assignment";
        let (p, names) = match self.place(&target.names) {
            Ok(p) => p,
            // (What is wrong with the target is found as the statement is prepared.)
            Err(err) => return self.spi(KIND, shown, 0, |_| Err(err)),
        };
        let part = target.sql.as_deref().filter(|_| target.more || names < target.names.parts.len());
        let to = match part {
            Some(sql) => To::Part { slot: p.slot, field: p.field, ty: &p.ty, names, sql, pad: shown.len() - e.text.len() },
            None => To::Whole(&p.ty),
        };
        let (v, from) = self.eval_as(e, to, KIND, shown)?;
        let ty = if p.ty == DataType::Record { &from } else { &p.ty };
        // (Without a row the value is a NULL of the target's type already, which nothing is asked about:
        // the domain would have been asked in the query.)
        let Some(v) = v else {
            self.store(&p, Value::Null, ty, None)?;
            if part.is_none() {
                self.reshaped(&p, None);
            }
            return Ok(());
        };
        // (A composite value goes into a composite variable field by field: exec_move_row.)
        if part.is_none() && matches!(p.ty, DataType::Row(_)) {
            let width = match &v {
                Value::Record(r) => Some(r.len()),
                _ => None,
            };
            self.put(&p, v, &from)?;
            self.reshaped(&p, width);
            return Ok(());
        }
        let checks = self.checks(&p)?;
        self.store(&p, v, ty, checks.as_deref())
    }

    /// `v`, a value of type `from`, into `p`: converted (exec_cast_value, exec_move_row), and checked.
    fn put(&mut self, p: &Place, v: Value, from: &DataType) -> Result<()> {
        let checks = self.checks(p)?;
        let v = self.cast_checked(v, from, &p.ty, checks.as_deref())?;
        self.store(p, v, if p.ty == DataType::Record { from } else { &p.ty }, checks.as_deref())
    }

    /// The coercion to the domain `p` is of, or that of a composite type whose fields are of some.
    fn checks(&self, p: &Place) -> Result<Option<Arc<crate::sql::expr::DomainCoerce>>> {
        let var = &self.vars[p.slot];
        let Some(f) = p.field else {
            return Ok(var.domain.clone());
        };
        if !var.dynamic
            && let Some(d) = &var.domain
        {
            let fields = &d.row.as_ref().unwrap_or(d).fields;
            return Ok(fields.iter().find(|(i, _)| *i == f).map(|(_, d)| d.clone()));
        }
        // A record's field type comes from its latest assignment, so the declaration couldn't find
        // this. (NEW's are looked for when one is assigned: most triggers don't.)
        let ctx = &self.cx();
        let DataType::Row(row) = &var.ty else { return Ok(None) };
        if ctx.with_catalog(|c| c.no_field_domains()) {
            return Ok(None);
        }
        match ctx.catalog().row_field_domains(row).and_then(|d| d.get(f).copied().flatten()) {
            Some(oid) => Binder::new(ctx, Vec::new()).domain_coerce(oid),
            None if matches!(p.ty, DataType::Row(_) | DataType::Array(_)) => Binder::new(ctx, Vec::new()).composite_coerce(&p.ty),
            None => Ok(None),
        }
    }

    fn eval_bool(&mut self, e: &PlExpr) -> Result<bool> {
        Ok(matches!(
            self.eval(e, Some(&DataType::Bool))?.0,
            Value::Bool(true)
        ))
    }

    fn eval_int(&mut self, e: &PlExpr, what: &str) -> Result<i64> {
        match self.eval(e, Some(&DataType::Int4))?.0 {
            Value::Int4(i) => Ok(i as i64),
            Value::Null => Err(Error::new(
                code::NULL_VALUE_NOT_ALLOWED,
                format!("{what} of FOR loop cannot be null"),
            )),
            v => Err(crate::error::internal(format!(
                "integer expected, got {v:?}"
            ))),
        }
    }

    fn eval_text(&mut self, e: &PlExpr) -> Result<Option<String>> {
        let (v, ty) = self.eval(e, None)?;
        Ok(match v {
            Value::Null => None,
            Value::Text(t) => Some(t.to_string()),
            v => Some(format_value(&v, &ty, self.cx().fmt())),
        })
    }

    // ── declarations ──

    /// A declared type, and the domain (or array of one) it names.
    fn resolve_type_domain(&self, t: &TypeSpec) -> Result<(DataType, Option<u32>)> {
        if let TypeSpec::ArrayOf(inner) = t {
            let (ty, _) = self.resolve_type_domain(inner)?;
            return Ok((DataType::array_of(ty), None));
        }
        if let TypeSpec::TypeOf(parts) = t {
            if parts.len() == 1
                && let Some(s) = self.lookup(&parts[0])
            {
                return Ok((self.vars[s].ty.clone(), self.vars[s].declared_domain()));
            }
            if parts.len() == 2
                && let Some(s) = self.lookup(&parts[0])
                && let DataType::Row(f) = &self.vars[s].ty
                && let Some((_, ty)) = f.iter().find(|(n, _)| *n == parts[1])
            {
                return Ok((ty.clone(), None));
            }
            // label.variable%TYPE
            if parts.len() == 2
                && let Some(s) = self.label_lookup(&parts[0], &parts[1])
            {
                return Ok((self.vars[s].ty.clone(), self.vars[s].declared_domain()));
            }
        }
        // (Resolved as the function was compiled: a path set since doesn't matter.)
        self.func.declared(self.ctx, t)
    }

    fn declare(&mut self, d: &Decl) -> Result<()> {
        match &d.kind {
            DeclKind::Var {
                ty,
                constant,
                not_null,
                default,
                collate,
            } => {
                let (ty, domain) = self.resolve_type_domain(ty)?;
                let domain = match domain {
                    Some(d) => Binder::new(&self.cx(), Vec::new()).domain_coerce(d)?,
                    // (A composite whose fields are of domains: what is assigned to the
                    // variable, or to one of its fields, is checked against them.)
                    None if matches!(ty, DataType::Row(_) | DataType::Array(_))
                        && !self.cx().with_catalog(|c| c.no_field_domains()) =>
                    {
                        Binder::new(&self.cx(), Vec::new()).composite_coerce(&ty)?
                    }
                    None => None,
                };
                // (A `record` with a value takes that value's shape, as when it is assigned.)
                let mut shape = None;
                let value = match default {
                    // (exec_assign_value: a record takes only a composite value.)
                    Some(e) if matches!(ty, DataType::Row(_) | DataType::Record) => {
                        let (v, from) = self.eval(e, None)?;
                        if !v.is_null() && !matches!(from, DataType::Row(_) | DataType::Record) {
                            return Err(Error::new(code::DATATYPE_MISMATCH, "cannot assign non-composite value to a record variable"));
                        }
                        let v = self.cast(v, &from, &ty)?;
                        shape = Some(from).filter(|_| ty == DataType::Record && !v.is_null());
                        v
                    }
                    Some(e) => self.eval(e, Some(&ty))?.0,
                    None => Value::Null,
                };
                // (A composite variable without a DEFAULT starts out NULL as a whole: its
                // fields' domains have nothing to check yet.)
                if let Some(dc) = &domain
                    && (default.is_some() || dc.fields.is_empty())
                {
                    dc.check(&value, &self.cx())?;
                }
                if *not_null && value.is_null() {
                    return Err(Error::new(
                        code::NULL_VALUE_NOT_ALLOWED,
                        format!(
                            "null value cannot be assigned to variable \"{}\" declared NOT NULL",
                            d.name
                        ),
                    ));
                }
                let slot = self.push_var(&d.name, ty, value);
                if let Some(shape) = shape {
                    self.vars[slot].ty = shape;
                }
                if !collate.is_empty()
                    && let Some(c) = crate::types::collation::resolve(
                        &self.cx().catalog(),
                        &self.cx().search_path,
                        collate,
                    )?
                {
                    self.vars[slot].coll = Some(crate::types::collation::identity(&c));
                }
                self.vars[slot].constant = *constant;
                self.vars[slot].not_null = *not_null;
                self.vars[slot].domain = domain;
            }
            DeclKind::Alias(target) => {
                let slot = match target.strip_prefix('$') {
                    Some(n) => n
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n >= 1 && *n <= self.vars.len())
                        .map(|n| n - 1),
                    None => match target.split_once('.') {
                        Some((label, name)) => self.label_lookup(label, name),
                        None => self.lookup(target),
                    },
                };
                let Some(slot) = slot else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!("variable \"{target}\" does not exist"),
                    ));
                };
                self.scope.push((d.name.clone(), slot));
            }
            DeclKind::Cursor {
                query,
                args,
                scroll,
            } => {
                // (Its parameters are variables of the block: NULL until it is opened, which their domains have to allow.)
                let mut params = Vec::with_capacity(args.len());
                for (n, t) in args {
                    let (ty, domain) = self.resolve_type_domain(t)?;
                    if let Some(d) = domain
                        && let Some(dc) = Binder::new(&self.cx(), Vec::new()).domain_coerce(d)?
                    {
                        dc.check(&Value::Null, &self.cx())?;
                    }
                    params.push((n.clone(), ty, domain));
                }
                // A bound cursor's portal is named after its variable unless reassigned.
                // Null until OPEN names the portal (PostgreSQL 16+).
                let slot = self.push_var(&d.name, DataType::Refcursor, Value::Null);
                self.cursor_defs.insert(slot, (query.clone(), params, *scroll));
            }
        }
        Ok(())
    }

    // ── assignment ──

    /// The variable `names` name, and how many of them do it (plpgsql_ns_lookup): innermost block
    /// first, a variable of that name before the block's label. Where more names follow only a
    /// composite variable is one.
    fn resolve(&self, names: &[String]) -> Option<(usize, usize)> {
        let one = |s: usize, used: usize| used == names.len() || matches!(self.vars[s].ty, DataType::Row(_) | DataType::Record);
        let mut end = self.scope.len();
        for k in (0..=self.blocks.len()).rev() {
            let start = if k == 0 { 0 } else { self.blocks[k - 1] };
            let find = |name: &String, used: usize| self.scope[start..end].iter().rev().find(|(n, s)| n == name && one(*s, used)).map(|(_, s)| (*s, used));
            let labelled = || match names {
                [label, name, ..] if self.labels.iter().any(|(l, _, inner)| *inner == k && l == label) => find(name, 2),
                _ => None,
            };
            if let Some(r) = find(&names[0], 1).or_else(labelled) {
                return Some(r);
            }
            end = start;
        }
        let n: usize = names[0].strip_prefix('$')?.parse().ok()?;
        self.dollar.get(n.checked_sub(1)?).copied().filter(|&s| one(s, 1)).map(|s| (s, 1))
    }

    /// The variable or field a target names, and how many of its names do.
    fn place(&self, t: &Target) -> Result<(Place, usize)> {
        let (slot, mut names) = self.resolve(&t.parts).ok_or_else(|| {
            Error::new(
                code::SYNTAX_ERROR,
                format!("\"{}\" is not a known variable", t.parts.join(".")),
            )
        })?;
        let var = &self.vars[slot];
        if var.constant {
            return Err(Error::new(
                "22005",
                format!("variable \"{}\" is declared CONSTANT", var.name),
            ));
        }
        let unassigned = || {
            Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("record \"{}\" is not assigned yet", var.name))
                .detail("The tuple structure of a not-yet-assigned record is indeterminate.")
        };
        let (field, ty) = match (t.parts.get(names), &var.ty) {
            (None, _) if var.dynamic => (None, DataType::Record),
            (None, ty) => (None, ty.clone()),
            // (In a trigger, a record that was assigned a NULL has no fields to set. NEW and OLD, the first two
            // variables, have them where there is no such row, until they are assigned one.)
            (Some(_), DataType::Row(_))
                if self.ret == DataType::Trigger && if slot < 2 { self.emptied[slot] } else { var.dynamic && var.value.is_null() } =>
            {
                return Err(unassigned());
            }
            (Some(f), DataType::Row(fields)) => match fields.iter().position(|(n, _)| n == f) {
                Some(i) => (Some(i), fields[i].1.clone()),
                None => {
                    return Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("record \"{}\" has no field \"{f}\"", var.name),
                    ));
                }
            },
            (Some(_), _) => {
                return Err(unassigned());
            }
        };
        names += usize::from(field.is_some());
        Ok((Place { slot, field, ty }, names))
    }

    /// `checks`: the domain of `p` itself (`Interp::checks`), asked about `v`. (What a composite type's
    /// fields are of was asked where the value was made one of the type: `cast_checked`.)
    fn store(&mut self, p: &Place, v: Value, vty: &DataType, checks: Option<&crate::sql::expr::DomainCoerce>) -> Result<()> {
        let ctx = &self.cx();
        if p.slot < 2 && p.field.is_none() {
            self.emptied[p.slot] = v.is_null();
            self.misshapen[p.slot] = None;
        }
        let var = &mut self.vars[p.slot];
        let Some(f) = p.field else {
            if var.not_null && v.is_null() {
                return Err(Error::new(
                    code::NULL_VALUE_NOT_ALLOWED,
                    format!(
                        "null value cannot be assigned to variable \"{}\" declared NOT NULL",
                        var.name
                    ),
                ));
            }
            if let Some(d) = checks.filter(|d| d.fields.is_empty()) {
                d.check(&v, ctx)?;
            }
            if var.dynamic {
                // A record variable takes the shape of what's assigned.
                var.ty = vty.clone();
            }
            var.value = v;
            return Ok(());
        };
        if let Some(d) = checks.filter(|d| d.fields.is_empty()) {
            d.check(&v, ctx)?;
        }
        let DataType::Row(row) = &var.ty else {
            unreachable!()
        };
        let mut items = match &var.value {
            Value::Record(items) => items.to_vec(),
            _ => vec![Value::Null; row.len()],
        };
        items[f] = v;
        let whole = Value::Record(Arc::new(items));
        if let Some(d) = var.domain.as_ref().filter(|d| d.fields.is_empty()) {
            d.check(&whole, ctx)?;
        }
        var.value = whole;
        Ok(())
    }

    /// Cast a value at run time (assignment rules).
    fn cast(&self, v: Value, from: &DataType, to: &DataType) -> Result<Value> {
        self.cast_checked(v, from, to, None)
    }

    /// `cast`; `checks`: `to`'s coercion, whose fields' domains are asked about each field as the value
    /// is made one of the type. A value of the type already, and a field of its domain already, isn't
    /// asked again; the domain itself is asked by the caller.
    fn cast_checked(&self, v: Value, from: &DataType, to: &DataType, checks: Option<&crate::sql::expr::DomainCoerce>) -> Result<Value> {
        if v.is_null() || from == to || *to == DataType::Record {
            return Ok(v);
        }
        let row = checks.and_then(|c| c.row.as_deref().or_else(|| (!c.fields.is_empty()).then_some(c)));
        if let (DataType::Row(fields), Value::Record(items)) = (to, &v) {
            let from_fields: Vec<DataType> = match from {
                DataType::Row(ff) => ff.iter().map(|(_, t)| t.clone()).collect(),
                _ => vec![DataType::Unknown; items.len()],
            };
            let have = match from {
                DataType::Row(ff) if row.is_some() => self.cx().catalog().row_field_domains(ff),
                _ => None,
            };
            let mut out = Vec::with_capacity(fields.len());
            for (i, (_, t)) in fields.iter().enumerate() {
                let item = items.get(i).cloned().unwrap_or(Value::Null);
                let ft = from_fields.get(i).cloned().unwrap_or(DataType::Unknown);
                let own = row.and_then(|r| r.fields.iter().find(|(j, _)| *j == i)).map(|(_, d)| &**d);
                let item = self.cast_checked(item, &ft, t, own)?;
                if let Some(d) = own.filter(|d| d.fields.is_empty())
                    && have.as_ref().and_then(|h| h.get(i).copied().flatten()) != Some(d.oid)
                {
                    d.check(&item, &self.cx())?;
                }
                out.push(item);
            }
            return Ok(Value::Record(Arc::new(out)));
        }
        let v = exec_cast_value(v, from, to, &self.cx())?;
        if let Some(r) = row {
            r.check(&v, &self.cx())?;
        }
        Ok(v)
    }

    /// A row of `width` columns was assigned to `p`: NEW and OLD are records, which take its shape in Postgres.
    fn reshaped(&mut self, p: &Place, width: Option<usize>) {
        if p.slot < 2
            && p.field.is_none()
            && let DataType::Row(rt) = &p.ty
        {
            self.misshapen[p.slot] = width.filter(|n| *n != rt.fields.len());
        }
    }

    /// Assign a result row to INTO / FOR targets.
    fn assign_row(&mut self, targets: &[Target], row: Option<Row>, cols: &[OutCol]) -> Result<()> {
        let have_row = row.is_some();
        let row = row.unwrap_or_else(|| vec![Value::Null; cols.len()]);
        if targets.len() == 1 {
            let p = self.place(&targets[0])?.0;
            if p.field.is_none()
                && matches!(p.ty, DataType::Record | DataType::Row(_))
            {
                // A typed record takes the row field by field unless the types match.
                if have_row
                    && let DataType::Row(rt) = &p.ty
                    && (rt.fields.len() != cols.len()
                        || rt.fields.iter().zip(cols).any(|((_, t), c)| *t != c.ty))
                {
                    let n = rt.fields.len();
                    self.multi_assign_check(n.saturating_sub(cols.len()), cols.len() > n)?;
                }
                let rty = record_type(cols);
                let v = Value::Record(Arc::new(row));
                if have_row {
                    self.put(&p, v, &rty)?;
                } else {
                    let v = self.cast(v, &rty, &p.ty)?;
                    // (exec_move_row without a row: a row of NULLs, which no domain is asked about, its own
                    // or its fields'.)
                    if p.slot < 2 {
                        self.emptied[p.slot] = false;
                    }
                    let var = &mut self.vars[p.slot];
                    if var.dynamic {
                        var.ty = if p.ty == DataType::Record { rty } else { p.ty.clone() };
                    }
                    var.value = v;
                }
                self.reshaped(&p, Some(cols.len()));
                return Ok(());
            }
        }
        if have_row {
            let n = targets.len();
            self.multi_assign_check(n.saturating_sub(cols.len()), cols.len() > n)?;
        }
        for (i, t) in targets.iter().enumerate() {
            let p = self.place(t)?.0;
            let v = row.get(i).cloned().unwrap_or(Value::Null);
            let from = cols
                .get(i)
                .map(|c| c.ty.clone())
                .unwrap_or(DataType::Unknown);
            self.put(&p, v, &from)?;
        }
        Ok(())
    }

    // ── statements ──

    fn block(&mut self, b: &Block) -> Result<Flow> {
        let (nv, ns, nl) = (self.vars.len(), self.scope.len(), self.labels.len());
        self.blocks.push(ns);
        if let Some(l) = &b.label {
            self.labels.push((l.clone(), ns, self.blocks.len()));
        }
        let r = self.block_inner(b);
        self.vars.truncate(nv);
        self.scope.truncate(ns);
        self.labels.truncate(nl);
        self.blocks.pop();
        match r? {
            Flow::Exit(Some(l)) if b.label.as_deref() == Some(l.as_str()) => Ok(Flow::Normal),
            f => Ok(f),
        }
    }

    fn block_inner(&mut self, b: &Block) -> Result<Flow> {
        if !b.decls.is_empty() {
            let prev = self.cx().sess.frame_at(self.frame);
            for d in &b.decls {
                // The line of the variable being initialized.
                self.cx().sess.set_frame(
                    self.frame,
                    PlAt::Text(
                        Some(d.line),
                        "during statement block local variable initialization",
                    ),
                );
                self.declare(d)?;
            }
            self.cx().sess.set_frame(self.frame, prev);
        }
        if b.handlers.is_empty() {
            return self.stmts(&b.body);
        }
        self.savepoints += 1;
        let sp = format!(
            "\u{1}plpgsql_{}_{}",
            DEPTH.with(|d| d.get()),
            self.savepoints
        );
        self.cx().txn.borrow_mut().savepoint(&sp);
        let level = self.cx().sess.settings.borrow_mut().subxact_enter();
        let r = self.stmts(&b.body);
        let e = match r {
            Ok(f) => {
                self.cx().sess.settings.borrow_mut().subxact_leave(level, true);
                let depth = self.cx().txn.borrow().subtxn_depth();
                self.cx().txn.borrow_mut().release_savepoint(&sp)?;
                crate::session::cursor::end_subtransactions(self.cx().sess, depth, true);
                crate::ext::postgres_fdw::connection::subxacts_end(self.cx().sess, depth + 1, depth + 1, true)?;
                return Ok(f);
            }
            Err(e) => e,
        };
        self.cx().sess.settings.borrow_mut().subxact_leave(level, false);
        {
            let depth = self.cx().txn.borrow().subtxn_depth();
            let mut txn = self.cx().txn.borrow_mut();
            txn.rollback_to(&sp)?;
            txn.release_savepoint(&sp)?;
            drop(txn);
            crate::session::cursor::end_subtransactions(self.cx().sess, depth, false);
            let _ = crate::ext::postgres_fdw::connection::subxacts_end(self.cx().sess, depth + 1, depth + 1, false);
        }
        if e.severity == crate::error::Severity::Fatal {
            return Err(e);
        }
        // (A wait for a lock says that it was canceled when the session was terminated: no handler has a say in that.)
        if let Some(end) = crate::exec::client_end() {
            return Err(end.error);
        }
        let Some(h) = b
            .handlers
            .iter()
            .find(|h| h.conditions.iter().any(|c| matches_condition(c, e.code)))
        else {
            return Err(e);
        };
        // Caught: its CONTEXT is where it was raised (as RAISE; rethrows it).
        let e = e.in_frames(&self.cx().sess.frames.borrow());
        let ns = self.scope.len();
        let nv = self.vars.len();
        self.push_var("sqlstate", DataType::Text, text(e.code));
        self.push_var("sqlerrm", DataType::Text, text(&e.message));
        self.errors.push(e);
        let r = self.stmts(&h.body);
        self.errors.pop();
        self.scope.truncate(ns);
        self.vars.truncate(nv);
        r
    }

    fn stmts(&mut self, list: &[Stmt]) -> Result<Flow> {
        for s in list {
            match self.stmt(s)? {
                Flow::Normal => {}
                f => return Ok(f),
            }
        }
        Ok(Flow::Normal)
    }

    /// What a loop does with its body's flow: `None` = keep looping, `Some(f)` = leave with f.
    fn loop_flow(f: Flow, label: &Option<String>) -> Option<Flow> {
        match f {
            Flow::Normal => None,
            Flow::Continue(None) => None,
            Flow::Continue(Some(l)) if label.as_deref() == Some(l.as_str()) => None,
            Flow::Exit(None) => Some(Flow::Normal),
            Flow::Exit(Some(l)) if label.as_deref() == Some(l.as_str()) => Some(Flow::Normal),
            f => Some(f),
        }
    }

    /// Run a statement; while it runs, errors and notices say it is where they come from.
    fn stmt(&mut self, s: &Stmt) -> Result<Flow> {
        self.resync();
        let prev = self.cx().sess.frame_at(self.frame);
        self.cx()
            .sess
            .set_frame(self.frame, PlAt::Stmt(s.line, stmt_kind(&s.kind)));
        let r = self.stmt_inner(s);
        // A failed statement stays the one errors are reported at.
        if r.is_ok() {
            self.cx().sess.set_frame(self.frame, prev);
        }
        r
    }

    fn stmt_inner(&mut self, s: &Stmt) -> Result<Flow> {
        self.cx().check()?;
        match &s.kind {
            StmtKind::Assign {
                target,
                expr,
                shown,
            } => {
                self.assign(target, expr, shown)?;
            }
            StmtKind::If { branches, else_ } => {
                for (c, body) in branches {
                    if self.eval_bool(c)? {
                        return self.stmts(body);
                    }
                }
                if let Some(e) = else_ {
                    return self.stmts(e);
                }
            }
            StmtKind::Case {
                operand,
                whens,
                else_,
            } => {
                let ns = (self.vars.len(), self.scope.len());
                if let Some((name, e)) = operand {
                    let (v, ty) = self.eval(e, None)?;
                    self.push_var(name, ty, v);
                }
                let mut hit = None;
                for (i, (c, _)) in whens.iter().enumerate() {
                    if self.eval_bool(c)? {
                        hit = Some(i);
                        break;
                    }
                }
                self.vars.truncate(ns.0);
                self.scope.truncate(ns.1);
                match (hit, else_) {
                    (Some(i), _) => return self.stmts(&whens[i].1),
                    (None, Some(e)) => return self.stmts(e),
                    (None, None) => {
                        return Err(Error::new("20000", "case not found")
                            .hint("CASE statement is missing ELSE part."));
                    }
                }
            }
            StmtKind::Loop { label, body } => loop {
                let f = self.stmts(body)?;
                if let Some(f) = Self::loop_flow(f, label) {
                    return Ok(f);
                }
                self.cx().check()?;
            },
            StmtKind::While { label, cond, body } => {
                while self.eval_bool(cond)? {
                    let f = self.stmts(body)?;
                    if let Some(f) = Self::loop_flow(f, label) {
                        return Ok(f);
                    }
                }
            }
            StmtKind::ForInt {
                label,
                var,
                reverse,
                lower,
                upper,
                step,
                body,
            } => {
                let lo = self.eval_int(lower, "lower bound")?;
                let hi = self.eval_int(upper, "upper bound")?;
                let by = match step {
                    Some(e) => {
                        let s = self.eval_int(e, "BY value")?;
                        if s <= 0 {
                            return Err(Error::new(
                                code::INVALID_PARAMETER_VALUE,
                                "BY value of FOR loop must be greater than zero",
                            ));
                        }
                        s
                    }
                    None => 1,
                };
                let (nv, ns) = (self.vars.len(), self.scope.len());
                // (The loop's label names its variable.)
                let (nl, nb) = (self.labels.len(), self.blocks.len());
                if let Some(l) = label {
                    self.blocks.push(ns);
                    self.labels.push((l.clone(), ns, nb + 1));
                }
                let slot = self.push_var(var, DataType::Int4, Value::Null);
                let mut i = lo;
                let mut any = false;
                let mut out = Flow::Normal;
                while if *reverse { i >= hi } else { i <= hi } {
                    any = true;
                    self.vars[slot].value = Value::Int4(i as i32);
                    let f = self.stmts(body);
                    let f = match f {
                        Ok(f) => f,
                        Err(e) => {
                            self.vars.truncate(nv);
                            self.scope.truncate(ns);
                            self.labels.truncate(nl);
                            self.blocks.truncate(nb);
                            return Err(e);
                        }
                    };
                    if let Some(f) = Self::loop_flow(f, label) {
                        out = f;
                        break;
                    }
                    i = if *reverse { i - by } else { i + by };
                    if i > i32::MAX as i64 || i < i32::MIN as i64 {
                        break;
                    }
                }
                self.vars.truncate(nv);
                self.scope.truncate(ns);
                self.labels.truncate(nl);
                self.blocks.truncate(nb);
                self.set_found(any);
                return Ok(out);
            }
            StmtKind::ForQuery {
                label,
                targets,
                query,
                body,
            } => {
                // PostgreSQL runs these loops through an unnamed portal.
                // Its rows are fetched outside SPI: only preparing it is a query's frame.
                let (rows, cols) = match query {
                    QuerySrc::Static(q) => {
                        let c =
                            self.spi("SQL statement", &q.text, 0, |me| me.compile(q, true, To::Own))?;
                        cursor_plan(&self.cx(), &c)?;
                        if self.read_only {
                            self.spi("SQL statement", &q.text, 0, |me| me.check_read_only(&c))?;
                        }
                        // (EXPLAIN returns its plan's lines like a query.)
                        let cols = match &*c {
                            Compiled::Query { cols, .. } => Some(cols.clone()),
                            Compiled::Utility(n)
                                if matches!(n.node.as_ref(), Some(NodeEnum::ExplainStmt(_))) =>
                            {
                                None
                            }
                            _ => {
                                return Err(Error::new(
                                    code::SYNTAX_ERROR,
                                    "cannot open a non-SELECT query in a FOR loop",
                                ));
                            }
                        };
                        self.next_portal();
                        match (cols, &*c) {
                            (Some(cols), _) => (self.run(&c)?.0, cols),
                            (None, Compiled::Utility(n)) => {
                                let Some(NodeEnum::ExplainStmt(e)) = n.node.as_ref() else {
                                    unreachable!()
                                };
                                let cx = self.cx();
                                let child = cx.child(&[]);
                                let r = crate::session::explain_spi::explain(&child, e, Vec::new());
                                self.cx()
                                    .notices
                                    .borrow_mut()
                                    .extend(child.notices.borrow_mut().drain(..));
                                r?
                            }
                            _ => unreachable!(),
                        }
                    }
                    QuerySrc::Dynamic(q, using) => {
                        self.next_portal();
                        let (rows, cols, _) = self.execute(q, using, Dynamic::Cursor)?;
                        (rows, cols)
                    }
                };
                let any = !rows.is_empty();
                if !any {
                    // (exec_for_query: without a row its variables are set to NULL.)
                    self.assign_row(targets, None, &cols)?;
                }
                for row in rows {
                    self.assign_row(targets, Some(row), &cols)?;
                    let f = self.stmts(body)?;
                    if let Some(f) = Self::loop_flow(f, label) {
                        self.set_found(any);
                        return Ok(f);
                    }
                }
                self.set_found(any);
            }
            StmtKind::ForEach {
                label,
                targets,
                slice,
                array,
                body,
            } => {
                let (v, ty) = self.eval(array, None)?;
                let arr = match v {
                    Value::Array(a) => a,
                    Value::Null => {
                        return Err(Error::new(
                            code::NULL_VALUE_NOT_ALLOWED,
                            "FOREACH expression must not be null",
                        ));
                    }
                    _ => {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            format!(
                                "FOREACH expression must yield an array, not type {}",
                                ty.display()
                            ),
                        ));
                    }
                };
                // (exec_stmt_foreach_a: the loop variable must be an array exactly when
                // slicing, and the slice within the array's dimensions.)
                if targets.len() == 1 {
                    let p = self.place(&targets[0])?.0;
                    let is_array = matches!(p.ty, DataType::Array(_));
                    if *slice > 0 && !is_array {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "FOREACH ... SLICE loop variable must be of an array type",
                        ));
                    }
                    if *slice == 0 && is_array {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "FOREACH loop variable must not be of an array type",
                        ));
                    }
                }
                let ndim = arr.dims.len();
                if *slice > ndim {
                    return Err(Error::new(
                        "2202E",
                        format!("slice dimension ({slice}) is out of the valid range 0..{ndim}"),
                    ));
                }
                let elem = arr.elem.clone();
                let items: Vec<(Value, DataType)> = if *slice >= 1 {
                    // Each item: the array of the last `slice` dimensions (lower bounds 1).
                    let sub: Vec<(usize, i32)> =
                        arr.dims[ndim - slice..].iter().map(|d| (d.0, 1)).collect();
                    let width = sub.iter().map(|d| d.0).product::<usize>().max(1);
                    arr.items
                        .chunks(width)
                        .map(|c| {
                            (
                                Value::Array(Arc::new(ArrayValue {
                                    elem: elem.clone(),
                                    dims: sub.clone(),
                                    items: c.to_vec(),
                                })),
                                DataType::array_of(elem.clone()),
                            )
                        })
                        .collect()
                } else {
                    arr.items
                        .iter()
                        .map(|v| (v.clone(), elem.clone()))
                        .collect()
                };
                for (v, vty) in items {
                    let cols: Vec<OutCol> = match (&vty, &v) {
                        (DataType::Row(f), _) => f
                            .iter()
                            .map(|(n, t)| OutCol::new(n.clone(), t.clone()))
                            .collect(),
                        _ => vec![OutCol::new("", vty.clone())],
                    };
                    let row = match v {
                        Value::Record(r) if targets.len() > 1 => r.to_vec(),
                        v => vec![v],
                    };
                    let composite = |t: &DataType| matches!(t, DataType::Record | DataType::Row(_));
                    // (One target takes the element whole, a composite one too: a record its tuple
                    // descriptor, a scalar its text.)
                    if targets.len() == 1 {
                        let p = self.place(&targets[0])?.0;
                        if p.field.is_none() && composite(&p.ty) && !composite(&vty) && !row[0].is_null() {
                            return Err(Error::new(code::DATATYPE_MISMATCH, "cannot assign non-composite value to a record variable"));
                        }
                        self.put(&p, row[0].clone(), &vty)?;
                    } else if !composite(&vty) && !row[0].is_null() {
                        return Err(Error::new(code::DATATYPE_MISMATCH, "cannot assign non-composite value to a row variable"));
                    } else {
                        self.assign_row(targets, Some(row), &cols)?;
                    }
                    let f = self.stmts(body)?;
                    if let Some(f) = Self::loop_flow(f, label) {
                        return Ok(f);
                    }
                }
            }
            StmtKind::Exit { exit, label, cond } => {
                let go = match cond {
                    Some(c) => self.eval_bool(c)?,
                    None => true,
                };
                if go {
                    return Ok(if *exit {
                        Flow::Exit(label.clone())
                    } else {
                        Flow::Continue(label.clone())
                    });
                }
            }
            StmtKind::Return(e) => {
                if let Some(e) = e {
                    if self.ret == DataType::Void {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "RETURN cannot have a parameter in function returning void",
                        ));
                    }
                    if self.returns_set {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "RETURN cannot have a parameter in function returning set",
                        )
                        .hint("Use RETURN NEXT or RETURN QUERY."));
                    }
                    if !self.out_slots.is_empty() {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            "RETURN cannot have a parameter in function with OUT parameters",
                        ));
                    }
                    let target = match &self.ret {
                        DataType::Trigger | DataType::Record => None,
                        t => Some(t.clone()),
                    };
                    // A scalar is cast to the return type as the function exits.
                    if let Some(t) = &target
                        && !matches!(t, DataType::Row(_))
                    {
                        let (v, ty) = self.eval(e, None)?;
                        self.ret_val = Some(v);
                        self.ret_ty = Some(ty);
                    } else if self.ret == DataType::Trigger || matches!(target, Some(DataType::Row(_))) {
                        // A composite as it is: its row type is checked as the function
                        // exits (exec_stmt_return, then convert_tuples_by_position).
                        let (v, ty) = self.eval(e, None)?;
                        if self.ret == DataType::Trigger {
                            self.ret_width = (0..2).find_map(|i| match (&self.vars[i].value, &v) {
                                (Value::Record(a), Value::Record(b)) if Arc::ptr_eq(a, b) => self.misshapen[i],
                                _ => None,
                            });
                        }
                        if !v.is_null() && !matches!(ty, DataType::Row(_) | DataType::Record) {
                            return Err(Error::new(
                                code::DATATYPE_MISMATCH,
                                "cannot return non-composite value from function returning composite type",
                            ));
                        }
                        self.ret_val = Some(v);
                        self.ret_ty = Some(ty);
                    } else {
                        let (v, _) = self.eval(e, target.as_ref())?;
                        self.ret_val = Some(v);
                    }
                }
                return Ok(Flow::Return);
            }
            StmtKind::ReturnNext(e) => {
                if !self.returns_set {
                    return Err(Error::new(
                        code::DATATYPE_MISMATCH,
                        "cannot use RETURN NEXT in a non-SETOF function",
                    ));
                }
                self.can_store()?;
                let row = match e {
                    None => {
                        if self.out_slots.is_empty() {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "RETURN NEXT must have a parameter",
                            ));
                        }
                        // (The one OUT parameter is the row. With several each is a value.)
                        if let [slot] = self.out_slots[..] {
                            self.instantiate(slot)?;
                        }
                        let row: Row = self.out_slots.iter().map(|&s| self.vars[s].value.clone()).collect();
                        row
                    }
                    Some(e) => {
                        if !self.out_slots.is_empty() {
                            return Err(Error::new(
                                code::DATATYPE_MISMATCH,
                                "RETURN NEXT cannot have a parameter in function with OUT parameters",
                            ));
                        }
                        let ret = self.ret.clone();
                        let target = if matches!(ret, DataType::Record | DataType::Row(_)) {
                            None
                        } else {
                            Some(&ret)
                        };
                        // (A variable, not an expression over one: `(v)` leaves it as it is.)
                        let variable = self.whole_variable(&e.text);
                        if let Some(slot) = variable {
                            self.instantiate(slot)?;
                        }
                        let (v, vty) = self.eval(e, target)?;
                        // (A row is returned as it is when its fields are of the result
                        // row's types, as declared, and refused otherwise: exec_stmt_return_next
                        // converts by position and coerces nothing. A row variable's
                        // mismatch has its own message.)
                        if let DataType::Row(want) = &ret
                            && !v.is_null()
                        {
                            match &vty {
                                DataType::Row(got) if want.oid == 0 || vty != ret.without_typmod() => {
                                    if let Some(detail) = row_mismatch(&self.cx(), want, got) {
                                        let what = if variable.is_some() {
                                            "wrong record type supplied in RETURN NEXT"
                                        } else {
                                            "returned record type does not match expected record type"
                                        };
                                        return Err(Error::new(code::DATATYPE_MISMATCH, what).detail(detail));
                                    }
                                    if got.oid == 0 && got.domains.is_none() {
                                        self.check_result_fields(&v)?;
                                    }
                                }
                                DataType::Row(_) => {}
                                // (A record of no known shape, FOREACH's over an array of
                                // rows: taken when it has the result row's width.)
                                DataType::Record if matches!(&v, Value::Record(items) if items.len() == want.fields.len()) => {
                                    self.check_result_fields(&v)?;
                                }
                                _ => return Err(Error::new(code::DATATYPE_MISMATCH, "wrong result type supplied in RETURN NEXT")),
                            }
                        }
                        if let Some(dc) = &self.ret_check {
                            dc.check(&v, &self.cx())?;
                        }
                        match (&ret, v) {
                            (DataType::Row(f), Value::Record(items)) if items.len() == f.len() => {
                                items.to_vec()
                            }
                            (DataType::Record, Value::Record(items)) => items.to_vec(),
                            // A null composite is a row of nulls.
                            (DataType::Row(f), Value::Null) => vec![Value::Null; f.len()],
                            (_, v) => vec![v],
                        }
                    }
                };
                self.result.push(row);
            }
            StmtKind::ReturnQuery(q) => {
                if !self.returns_set {
                    return Err(Error::new(
                        code::DATATYPE_MISMATCH,
                        "cannot use RETURN QUERY in a non-SETOF function",
                    ));
                }
                self.can_store()?;
                let (rows, cols, text) = match q {
                    QuerySrc::Static(q) => {
                        let c =
                            self.spi("SQL statement", &q.text, 0, |me| me.compile(q, true, To::Own))?;
                        self.spi("SQL statement", &q.text, 0, |me| {
                            must_return_tuples(&me.cx(), &c)?;
                            me.check_read_only(&c)
                        })?;
                        let Compiled::Query { cols, .. } = &*c else {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "RETURN QUERY needs a query",
                            ));
                        };
                        let cols = cols.clone();
                        (
                            self.spi("SQL statement", &q.text, 0, |me| me.run(&c))?.0,
                            cols,
                            q.text.clone(),
                        )
                    }
                    QuerySrc::Dynamic(q, using) => {
                        let (rows, cols, _) = self.execute(q, using, Dynamic::Tuples)?;
                        (rows, cols, self.last_sql.take().unwrap_or_default())
                    }
                };
                // The query's columns must be the result's (`convert_tuples_by_position`),
                // checked as it starts returning rows. (One OUT column makes the result a
                // scalar: its expected descriptor's column has no name.)
                let want: Vec<(String, DataType, Option<u32>)> =
                    match (&self.ret, self.out_slots.is_empty()) {
                        (_, false) => self
                            .out_slots
                            .iter()
                            .map(|&s| {
                                (
                                    if self.out_slots.len() == 1 { String::new() } else { self.vars[s].name.clone() },
                                    self.vars[s].ty.clone(),
                                    self.vars[s].declared_domain(),
                                )
                            })
                            .collect(),
                        (DataType::Row(f), true) => {
                            let domains = self.cx().catalog().row_field_domains(f);
                            f.iter().enumerate().map(|(i, (n, t))| {
                                (n.clone(), t.clone(), domains.as_ref().and_then(|d| d.get(i).copied().flatten()))
                            }).collect()
                        }
                        (DataType::Record, true) => cols
                            .iter()
                            .map(|c| (c.name.clone(), c.ty.clone(), c.domain))
                            .collect(),
                        (t, true) => vec![(String::new(), t.clone(), self.ret_domain)],
                    };
                let cx = self.cx();
                self.spi("SQL statement", &text, 0, |_| {
                    if want.len() != cols.len() {
                        return Err(Error::new(code::DATATYPE_MISMATCH, "structure of query does not match function result type")
                            .detail(format!("Number of returned columns ({}) does not match expected column count ({}).", cols.len(), want.len())));
                    }
                    for (i, (c, (name, t, dom))) in cols.iter().zip(&want).enumerate() {
                        // Unknown literals come out as text.
                        let got = if c.ty == DataType::Unknown { DataType::Text } else { c.ty.clone() };
                        let same = got.oid() == t.oid() && c.domain == *dom && (t.typmod() < 0 || got.typmod() == t.typmod());
                        if !same {
                            let got = match c.domain {
                                Some(d) => cx.catalog().format_type(&got, Some(d), &cx.search_path),
                                None => cx.catalog().format_type(&got, None, &cx.search_path),
                            };
                            let want = match dom {
                                Some(d) => cx.catalog().format_type(t, Some(*d), &cx.search_path),
                                None => cx.catalog().format_type(t, None, &cx.search_path),
                            };
                            return Err(Error::new(code::DATATYPE_MISMATCH, "structure of query does not match function result type")
                                .detail(format!("Returned type {got} does not match expected type {want} in column \"{name}\" (position {}).", i + 1)));
                        }
                    }
                    Ok(())
                })?;
                let want: Vec<DataType> = want.into_iter().map(|(_, t, _)| t).collect();
                let n = rows.len();
                for r in rows {
                    let mut out = Vec::with_capacity(r.len());
                    for ((v, c), t) in r.into_iter().zip(&cols).zip(&want) {
                        out.push(self.cast(v, &c.ty, t)?);
                    }
                    self.result.push(out);
                }
                self.row_count = n as u64;
                self.set_found(n > 0);
            }
            StmtKind::Raise(r) => self.raise(r)?,
            StmtKind::Assert { cond, message } => {
                let on = self
                    .ctx
                    .sess
                    .settings
                    .borrow()
                    .get_raw("plpgsql.check_asserts")
                    .is_none_or(|v| v != "off" && v != "false");
                if on && !self.eval_bool(cond)? {
                    let msg = match message {
                        Some(m) => self
                            .eval_text(m)?
                            .unwrap_or_else(|| "assertion failed".into()),
                        None => "assertion failed".into(),
                    };
                    return Err(Error::new("P0004", msg));
                }
            }
            StmtKind::Perform(e) => {
                let c = self.spi("SQL statement", &e.text, 0, |me| me.compile(e, true, To::Own))?;
                let started = std::time::Instant::now();
                let (rows, _) = self.spi("SQL statement", &e.text, 0, |me| me.run(&c))?;
                self.row_count = rows.len() as u64;
                self.set_found(!rows.is_empty());
                // (Its text is the SELECT it runs already: `parse` made it so.)
                self.pgss(&e.text, rows.len() as u64, started);
            }
            StmtKind::Sql { sql, into, shown } => self.sql(sql, into.as_ref(), shown)?,
            StmtKind::Execute { query, into, using } => {
                let (rows, cols, processed) = self.execute(query, using, Dynamic::Command)?;
                if let Some(into) = into {
                    if cols.is_empty() {
                        return Err(Error::new(
                            code::SYNTAX_ERROR,
                            "INTO used with a command that cannot return data",
                        ));
                    }
                    self.into(into, rows, &cols, false, None)?;
                } else {
                    self.row_count = processed;
                }
            }
            StmtKind::GetDiag { stacked, items } => {
                for (t, item) in items {
                    let v = if *stacked {
                        let Some(e) = self.errors.last() else {
                            return Err(Error::new(
                                "0Z002",
                                "GET STACKED DIAGNOSTICS cannot be used outside an exception handler",
                            ));
                        };
                        match item.as_str() {
                            "RETURNED_SQLSTATE" => text(e.code),
                            "MESSAGE_TEXT" => text(&e.message),
                            "PG_EXCEPTION_DETAIL" => text(e.detail.as_deref().unwrap_or("")),
                            "PG_EXCEPTION_HINT" => text(e.hint.as_deref().unwrap_or("")),
                            "PG_EXCEPTION_CONTEXT" => text(e.context.as_deref().unwrap_or("")),
                            "COLUMN_NAME" | "CONSTRAINT_NAME" | "PG_DATATYPE_NAME"
                            | "TABLE_NAME" | "SCHEMA_NAME" => {
                                let o = e.objects.as_deref();
                                let v = o.and_then(|o| match item.as_str() {
                                    "COLUMN_NAME" => o.column.as_deref(),
                                    "CONSTRAINT_NAME" => o.constraint.as_deref(),
                                    "PG_DATATYPE_NAME" => o.datatype.as_deref(),
                                    "TABLE_NAME" => o.table.as_deref(),
                                    _ => o.schema.as_deref(),
                                });
                                text(v.unwrap_or(""))
                            }
                            other => {
                                return Err(Error::new(
                                    code::SYNTAX_ERROR,
                                    format!(
                                        "diagnostics item {other} is not allowed in GET STACKED DIAGNOSTICS"
                                    ),
                                ));
                            }
                        }
                    } else {
                        match item.as_str() {
                            "ROW_COUNT" => Value::Int8(self.row_count as i64),
                            "PG_CONTEXT" => text(&self.cx().sess.context_now().unwrap_or_default()),
                            "PG_ROUTINE_OID" => Value::Oid(self.fn_oid),
                            other => {
                                return Err(Error::new(
                                    code::SYNTAX_ERROR,
                                    format!(
                                        "diagnostics item {other} is not allowed in GET CURRENT DIAGNOSTICS"
                                    ),
                                ));
                            }
                        }
                    };
                    let p = self.place(t)?.0;
                    let from = if matches!(v, Value::Int8(_)) {
                        DataType::Int8
                    } else {
                        DataType::Text
                    };
                    self.put(&p, v, &from)?;
                }
            }
            StmtKind::Block(b) => return self.block(b),
            StmtKind::Null => {}
            StmtKind::Open {
                cursor,
                scroll,
                src,
            } => {
                self.open_cursor(cursor, *scroll, src)?;
            }
            StmtKind::Fetch {
                cursor,
                kind,
                count,
                into,
                is_move,
            } => {
                let name = self.portal(cursor)?;
                let n = match count {
                    Some(c) => self.eval_int(c, "FETCH count")?,
                    None => 1,
                };
                use pg_query::protobuf::FetchDirection as D;
                let (dir, how) = match kind {
                    FetchKind::Next => (D::FetchForward, 1),
                    FetchKind::Prior => (D::FetchBackward, 1),
                    FetchKind::First => (D::FetchAbsolute, 1),
                    FetchKind::Last => (D::FetchAbsolute, -1),
                    FetchKind::Absolute => (D::FetchAbsolute, n),
                    FetchKind::Relative => (D::FetchRelative, n),
                    FetchKind::Forward => (D::FetchForward, n),
                    FetchKind::Backward => (D::FetchBackward, n),
                    FetchKind::ForwardAll => (D::FetchForward, i64::MAX),
                    FetchKind::BackwardAll => (D::FetchBackward, i64::MAX),
                };
                if !is_move
                    && (matches!(kind, FetchKind::ForwardAll | FetchKind::BackwardAll)
                        || matches!(kind, FetchKind::Forward | FetchKind::Backward) && n != 1)
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "FETCH statement cannot return multiple rows",
                    ));
                }
                let Some((rows, cols, n)) =
                    crate::session::cursor::fetch(&self.cx(), &name, dir, how, !is_move)?
                else {
                    return Err(no_cursor(&name));
                };
                if let Some(into) = into {
                    self.assign_row(&into.targets, rows.first().cloned(), &cols)?;
                }
                self.row_count = n;
                self.set_found(n > 0);
            }
            StmtKind::Close(cursor) => {
                let name = self.portal(cursor)?;
                if self.cx().sess.cursors.borrow_mut().remove(&name).is_none() {
                    return Err(no_cursor(&name));
                }
            }
            StmtKind::ForCursor {
                label,
                targets,
                cursor,
                args,
                body,
            } => {
                let unnamed = self
                    .lookup(cursor)
                    .is_some_and(|slot| self.vars[slot].value.is_null());
                let name = self.open_cursor(cursor, None, &OpenSrc::Bound(args.clone()))?;
                if let Some(c) = self.cx().sess.cursors.borrow_mut().get_mut(&name) {
                    c.pinned = true;
                }
                // The loop variable is implicitly a record of the loop's scope.
                let (nv, ns) = (self.vars.len(), self.scope.len());
                if let [t] = &targets[..]
                    && t.parts.len() == 1
                {
                    self.push_var(&t.parts[0], DataType::Record, Value::Null);
                }
                let r = (|| -> Result<Option<Flow>> {
                    let mut any = false;
                    loop {
                        let Some((rows, cols, _)) = crate::session::cursor::fetch(
                            &self.cx(),
                            &name,
                            pg_query::protobuf::FetchDirection::FetchForward,
                            1,
                            true,
                        )?
                        else {
                            return Err(no_cursor(&name));
                        };
                        let row = rows.into_iter().next();
                        let Some(row) = row else { break };
                        any = true;
                        self.assign_row(targets, Some(row), &cols)?;
                        let f = self.stmts(body)?;
                        if let Some(f) = Self::loop_flow(f, label) {
                            self.set_found(any);
                            return Ok(Some(f));
                        }
                    }
                    self.set_found(any);
                    Ok(None)
                })();
                self.vars.truncate(nv);
                self.scope.truncate(ns);
                self.cx().sess.cursors.borrow_mut().remove(&name);
                if unnamed && let Some(slot) = self.lookup(cursor) {
                    self.vars[slot].value = Value::Null;
                }
                if let Some(f) = r? {
                    return Ok(f);
                }
            }
            StmtKind::EndTxn { commit, chain } => {
                if self.atomic {
                    return Err(Error::new(
                        code::INVALID_TRANSACTION_TERMINATION,
                        "invalid transaction termination",
                    ));
                }
                crate::session::end_txn_in_routine(&self.cx(), *commit, *chain)?;
            }
            StmtKind::Call(e) => self.call(e)?,
            StmtKind::Unsupported(what) => {
                return Err(crate::error::unsupported(format!("{what} in PL/pgSQL")));
            }
        }
        Ok(Flow::Normal)
    }

    /// A static SQL statement.
    /// pg_stat_statements: a statement this routine ran (one level down from its caller).
    fn pgss(&self, text: &str, rows: u64, started: std::time::Instant) {
        if self.cx().sess.cluster.statements().is_none() {
            return;
        }
        let vars: Vec<(String, i32)> = self.scope.iter().map(|(n, slot)| (n.clone(), *slot as i32 + 1)).collect();
        crate::ext::pg_stat_statements::nested(self.cx().sess, text, &vars, rows, started.elapsed());
    }

    fn sql(&mut self, sql: &PlExpr, into: Option<&IntoClause>, shown: &str) -> Result<()> {
        let c = self.spi("SQL statement", shown, 0, |me| me.compile(sql, true, To::Own))?;
        let started = std::time::Instant::now();
        match &*c {
            Compiled::Query { cols, select, .. } => {
                let cols = cols.clone();
                let select = *select;
                let (rows, processed) = self.spi("SQL statement", shown, 0, |me| me.run(&c))?;
                self.pgss(&sql.text, if select { rows.len() as u64 } else { processed }, started);
                match into {
                    Some(into) => {
                        if cols.is_empty() {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "INTO used with a command that cannot return data",
                            ));
                        }
                        let n = if select { rows.len() as u64 } else { processed };
                        self.into(into, rows, &cols, !select, Some(&sql.text))?;
                        self.row_count = n;
                        self.set_found(n > 0);
                    }
                    None => {
                        if !cols.is_empty() {
                            return Err(Error::new(code::SYNTAX_ERROR, "query has no destination for result data")
                                .hint("If you want to discard the results of a SELECT, use PERFORM instead."));
                        }
                        self.row_count = processed;
                        self.set_found(processed > 0);
                    }
                }
            }
            Compiled::Utility(node) => {
                // (SPI returns a code for it, which exec_stmt_execsql reports.)
                if matches!(node.node, Some(NodeEnum::TransactionStmt(_))) {
                    return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "unsupported transaction command in PL/pgSQL"));
                }
                if self.read_only {
                    self.spi("SQL statement", shown, 0, |me| me.check_read_only(&c))?;
                }
                // SHOW returns a row, which a plain statement has nowhere to put.
                if into.is_none() && matches!(node.node, Some(NodeEnum::VariableShowStmt(_) | NodeEnum::ExplainStmt(_))) {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        "query has no destination for result data",
                    ));
                }
                if into.is_some() {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        "INTO used with a command that cannot return data",
                    ));
                }
                self.spi("SQL statement", shown, 0, |me| me.utility(node, &[]))?;
                self.row_count = 0;
                self.pgss(&sql.text, 0, started);
            }
        }
        Ok(())
    }

    /// Rows into an INTO target. `sql`: a static statement's text (`None` for EXECUTE,
    /// whose parameters are its USING values).
    fn into(
        &mut self,
        into: &IntoClause,
        rows: Vec<Row>,
        cols: &[OutCol],
        dml: bool,
        sql: Option<&str>,
    ) -> Result<()> {
        // print_strict_params: the values the statement was run with.
        let params = |me: &Self| -> Option<String> {
            if !me.func.strict_params {
                return None;
            }
            match sql {
                Some(sql) => me.expr_params(sql),
                None => me.using_params(),
            }
            .map(|p| format!("parameters: {p}"))
        };
        // too_many_rows doesn't apply to EXECUTE. (As the setting is for this statement: the
        // function may have changed it.)
        let too_many = if sql.is_some() && rows.len() > 1 { extra_check(&self.cx(), "too_many_rows") } else { None };
        if rows.len() > 1 && (into.strict || dml || too_many.is_some()) {
            let mut e = Error::new("P0003", "query returned more than one row");
            if let Some(d) = params(self) {
                e = e.detail(d);
            }
            if sql.is_some() {
                e = e.hint("Make sure the query returns a single row, or use LIMIT 1.");
            }
            if into.strict || dml || too_many == Some(true) {
                return Err(e);
            }
            e.severity = crate::error::Severity::Warning;
            self.cx().notice(e);
        }
        if rows.is_empty() && into.strict {
            let mut e = Error::new("P0002", "query returned no rows");
            if let Some(d) = params(self) {
                e = e.detail(d);
            }
            return Err(e);
        }
        self.assign_row(&into.targets, rows.into_iter().next(), cols)
    }

    /// `format_expr_params`: the variables a statement uses, `name = 'value'`, in the order
    /// they were declared.
    fn expr_params(&self, sql: &str) -> Option<String> {
        let b = sql.as_bytes();
        let mut slots = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c == b'\'' {
                i += 1;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                i += 1;
                continue;
            }
            if c.is_ascii_alphabetic() || c == b'_' || c == b'"' {
                let start = i;
                let name = if c == b'"' {
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        i += 1;
                    }
                    i += 1;
                    sql[start + 1..(i - 1).max(start + 1)].to_string()
                } else {
                    while i < b.len()
                        && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$')
                    {
                        i += 1;
                    }
                    sql[start..i].to_ascii_lowercase()
                };
                // `x.y`: a column of x, not a variable.
                let qualified = start > 0 && b[start - 1] == b'.';
                if !qualified
                    && let Some(slot) = self.lookup(&name)
                    && !slots.contains(&slot)
                {
                    slots.push(slot);
                }
                continue;
            }
            i += 1;
        }
        if slots.is_empty() {
            return None;
        }
        slots.sort_unstable();
        let parts: Vec<String> = slots
            .iter()
            .map(|&s| {
                let v = &self.vars[s];
                format!("{} = {}", v.name, quoted_param(&v.value, &v.ty, &self.cx()))
            })
            .collect();
        Some(parts.join(", "))
    }

    /// `format_preparedparamsdata`: an EXECUTE's USING values, `$n = 'value'`.
    fn using_params(&self) -> Option<String> {
        if self.last_using.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .last_using
            .iter()
            .enumerate()
            .map(|(i, (v, t))| format!("${} = {}", i + 1, quoted_param(v, t, &self.cx())))
            .collect();
        Some(parts.join(", "))
    }

    /// strict_multi_assignment: a row's field count differs from its target's (`missing`
    /// target fields without a source, and whether source fields are left over).
    fn multi_assign_check(&self, missing: usize, extra: bool) -> Result<()> {
        if missing == 0 && !extra {
            return Ok(());
        }
        let Some(error) = extra_check(&self.cx(), "strict_multi_assignment") else {
            return Ok(());
        };
        for _ in 0..missing + usize::from(extra) {
            let mut e = Error::new(
                code::DATATYPE_MISMATCH,
                "number of source and target fields in assignment does not match",
            )
            .detail(format!(
                "strict_multi_assignment check of {} is active.",
                if error { "extra_errors" } else { "extra_warnings" }
            ))
            .hint("Make sure the query returns the exact list of columns.");
            if error {
                return Err(e);
            }
            e.severity = crate::error::Severity::Warning;
            self.cx().notice(e);
        }
        Ok(())
    }

    /// Run a utility (DDL) statement.
    fn utility(&mut self, node: &Node, params: &[Value]) -> Result<()> {
        let Some(n) = node.node.as_ref() else {
            return Ok(());
        };
        match n {
            NodeEnum::TransactionStmt(_) => {
                return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "unsupported transaction command in PL/pgSQL"));
            }
            NodeEnum::DoStmt(d) => {
                let body = do_body(d)?;
                return run_do(&self.cx(), &body, self.atomic);
            }
            NodeEnum::CallStmt(c) => {
                let (f, args) = crate::session::bind_call(&self.cx(), c, params)?;
                let values = args
                    .iter()
                    .map(|e| eval(e, &[], &self.cx()))
                    .collect::<Result<Vec<_>>>()?;
                call_procedure(&self.cx(), &f, values, self.atomic)?;
                return Ok(());
            }
            NodeEnum::VariableSetStmt(v) => {
                return crate::session::routine_set(&self.cx(), v);
            }
            // SHOW returns a row, which a plain statement has nowhere to put.
            NodeEnum::VariableShowStmt(_) => {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    "query has no destination for result data",
                ));
            }
            _ => {}
        }
        let cx = self.cx();
        let child = cx.child(params);
        let r = spi_utility(&child, n);
        self.cx()
            .notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        r
    }

    /// EXECUTE: dynamic SQL, without access to variables. Returns rows, columns and the row count.
    fn execute(
        &mut self,
        q: &PlExpr,
        using: &[PlExpr],
        how: Dynamic,
    ) -> Result<(Vec<Row>, Vec<OutCol>, u64)> {
        let Some(sql) = self.eval_text(q)? else {
            return Err(Error::new(
                code::NULL_VALUE_NOT_ALLOWED,
                "query string argument of EXECUTE is null",
            ));
        };
        self.last_sql = Some(sql.clone());
        let mut vals = Vec::new();
        let mut types = Vec::new();
        for u in using {
            let (v, t) = self.eval(u, None)?;
            vals.push(v);
            types.push(if t == DataType::Unknown {
                DataType::Text
            } else {
                t
            });
        }
        self.last_using = vals.iter().cloned().zip(types.iter().cloned()).collect();
        let sess = self.cx().sess;
        let frame = || Frame::Query {
            kind: "SQL statement",
            text: sql.clone(),
            shift: 0,
        };
        let ctx = &self.cx();
        // (Several commands run in turn, without parameters: SPI_execute_extended.)
        let stmts = sess.framed(frame(), |_| {
            let stmts = parse_spi(ctx, &sql)?;
            if stmts.len() > 1 && !using.is_empty() {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    "cannot insert multiple commands into a prepared statement",
                ));
            }
            Ok(stmts)
        })?;
        let mut last = (Vec::new(), Vec::new(), 0);
        for raw in stmts {
            let text = crate::sql::parse::stmt_text(&sql, &raw).to_string();
            let Some(node) = raw.stmt else { continue };
            let started = std::time::Instant::now();
            let r = self.execute_node(*node, &sql, vals.clone(), types.clone(), how)?;
            crate::ext::pg_stat_statements::nested(self.cx().sess, &text, &[], r.2, started.elapsed());
            last = r;
        }
        self.row_count = last.2;
        Ok(last)
    }

    /// One command of an EXECUTE.
    fn execute_node(
        &mut self,
        node: pg_query::protobuf::Node,
        sql: &str,
        vals: Vec<Value>,
        types: Vec<DataType>,
        how: Dynamic,
    ) -> Result<(Vec<Row>, Vec<OutCol>, u64)> {
        let sess = self.cx().sess;
        let sql = sql.to_string();
        let frame = || Frame::Query {
            kind: "SQL statement",
            text: sql.clone(),
            shift: 0,
        };
        let node = Box::new(node);
        let cx = self.cx();
        let child = cx.child(&vals);
        let r = (|| -> Result<(Vec<Row>, Vec<OutCol>, u64)> {
            let bind = |ctx: &ExecCtx| {
                let mut b = Binder::new(ctx, types.clone()).of_trigger();
                // A one-shot plan: always custom, over the USING values (choose_custom_plan).
                b.param_consts = !vals.is_empty();
                sess.framed(frame(), |_| bind_node(&mut b, (*node).clone(), To::Own))
            };
            let compiled = crate::sql::binder::perms::locked(&child, bind(&child)?, Compiled::perms, bind)?;
            if matches!(how, Dynamic::Cursor) {
                cursor_plan(&child, &compiled)?;
            }
            // (What exec_stmt_dynexecute makes of SPI's codes.)
            if let (Dynamic::Command, Compiled::Utility(n)) = (how, &compiled)
                && matches!(n.node, Some(NodeEnum::TransactionStmt(_)))
            {
                return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "EXECUTE of transaction commands is not implemented"));
            }
            if self.read_only || matches!(how, Dynamic::Tuples) {
                sess.framed(frame(), |_| {
                    if matches!(how, Dynamic::Tuples) {
                        must_return_tuples(&child, &compiled)?;
                    }
                    self.check_read_only(&compiled)
                })?;
            }
            // (PostgreSQL's ran, and is undone.)
            if matches!(&compiled, Compiled::Utility(n) if matches!(n.node, Some(NodeEnum::SelectStmt(_)))) {
                return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "EXECUTE of SELECT ... INTO is not implemented")
                    .hint("You might want to use EXECUTE ... INTO or EXECUTE CREATE TABLE ... AS instead."));
            }
            let run = || -> Result<(Vec<Row>, Vec<OutCol>, u64)> {
                match compiled {
                    Compiled::Query {
                        plan,
                        cols,
                        perms,
                        simple,
                        ..
                    } => {
                        crate::sql::binder::perms::check(&perms, &child)?;
                        let rows = match simple {
                            Some(exprs) => vec![
                                exprs
                                    .iter()
                                    .map(|e| eval(e, &[], &child))
                                    .collect::<Result<Row>>()?,
                            ],
                            None => child.routine_command(|| collect(&plan, &child, None))?,
                        };
                        // (A SELECT of no columns has rows too.)
                        let n = if cols.is_empty() && rows.is_empty() {
                            child.processed.get()
                        } else {
                            rows.len() as u64
                        };
                        Ok((rows, cols, n))
                    }
                    Compiled::Utility(node) => {
                        match node.node.as_ref() {
                            Some(NodeEnum::VariableShowStmt(v)) if !v.name.eq_ignore_ascii_case("all") => {
                                let shown = child.sess.show(&v.name)?;
                                let cols = vec![OutCol::new(v.name.to_ascii_lowercase(), DataType::Text)];
                                return Ok((vec![vec![text(&shown)]], cols, 1));
                            }
                            // EXPLAIN returns its plan's lines.
                            Some(NodeEnum::ExplainStmt(e)) => {
                                let (rows, cols) =
                                    crate::session::explain_spi::explain(&child, e, types.clone())?;
                                let n = rows.len() as u64;
                                return Ok((rows, cols, n));
                            }
                            Some(NodeEnum::DoStmt(d)) => run_do(&child, &do_body(d)?, self.atomic)?,
                            Some(NodeEnum::CallStmt(c)) => {
                                let (f, args) = crate::session::bind_call(&child, c, &[])?;
                                let values = args
                                    .iter()
                                    .map(|e| eval(e, &[], &child))
                                    .collect::<Result<Vec<_>>>()?;
                                call_procedure(&child, &f, values, self.atomic)?;
                            }
                            Some(n) => spi_utility(&child, n)?,
                            None => {}
                        }
                        Ok((Vec::new(), Vec::new(), 0))
                    }
                }
            };
            // (A cursor's rows are fetched outside SPI.)
            if !matches!(how, Dynamic::Cursor) {
                sess.framed(frame(), |_| child.temp_cleanup.statement(run))
            } else {
                child.temp_cleanup.statement(run)
            }
        })();
        self.cx()
            .notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        r
    }

    // ── CALL ──

    /// `CALL proc(...)`: arguments may use variables; those passed for output parameters
    /// must be variables, and receive the values.
    fn call(&mut self, e: &PlExpr) -> Result<()> {
        let stmts = parse_spi(&self.cx(), &e.text).map_err(internal_pos)?;
        let node = stmts
            .into_iter()
            .next()
            .and_then(|s| s.stmt)
            .ok_or_else(|| Error::new(code::SYNTAX_ERROR, "syntax error in CALL"))?;
        let Some(NodeEnum::CallStmt(c)) = node.node else {
            return Err(Error::new(code::SYNTAX_ERROR, "syntax error in CALL"));
        };
        let fc = c
            .funccall
            .as_deref()
            .ok_or_else(|| Error::new(code::SYNTAX_ERROR, "syntax error in CALL"))?;
        let fname = crate::sql::binder::ast::names(&fc.funcname);
        let (schema, name) = match fname.as_slice() {
            [n] => (None, n.as_str()),
            [s, n] => (Some(s.as_str()), n.as_str()),
            _ => {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!(
                        "improper qualified name (too many dotted names): {}",
                        fname.join(".")
                    ),
                ));
            }
        };
        let cx = self.cx();
        let mut b = self.binder(&cx);
        let (f, args) = b
            .resolve_routine(schema, name, &fc.args, fc.func_variadic, fc.location, true)
            .map_err(internal_pos)?
            .expect("CALL resolves or fails");
        // Where each output parameter's value goes.
        let params = f.all_params();
        let mut targets = Vec::new();
        for (i, (pname, _, mode)) in params.iter().enumerate() {
            if !matches!(mode, 'o' | 'b') {
                continue;
            }
            let arg = fc.args.iter().find(|a| matches!(crate::sql::binder::ast::inner(a), Some(NodeEnum::NamedArgExpr(na)) if Some(&na.name) == pname.as_ref())).or_else(|| fc.args.get(i).filter(|a| !matches!(crate::sql::binder::ast::inner(a), Some(NodeEnum::NamedArgExpr(_)))));
            let arg = arg.map(|a| match crate::sql::binder::ast::inner(a) {
                Some(NodeEnum::NamedArgExpr(na)) => {
                    na.arg.as_deref().and_then(crate::sql::binder::ast::inner)
                }
                n => n,
            });
            let target = match arg.flatten() {
                Some(NodeEnum::ColumnRef(cr)) => {
                    let parts = crate::sql::binder::ast::names(&cr.fields);
                    let t = Target { parts };
                    self.place(&t).is_ok_and(|(_, names)| names == t.parts.len()).then_some(t)
                }
                _ => None,
            };
            let Some(t) = target else {
                let pname = pname.clone().unwrap_or_else(|| format!("${}", i + 1));
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!(
                        "procedure parameter \"{pname}\" is an output parameter but corresponding argument is not writable"
                    ),
                ));
            };
            targets.push(t);
        }
        if self.read_only {
            return self.spi("SQL statement", &e.text, 0, |_| Err(crate::session::cmdtag::not_allowed("CALL")));
        }
        b.perms.expressions(&args, &b.cat);
        crate::sql::binder::perms::check(&b.perms, &self.cx())?;
        let values: Vec<Value> = self.vars.iter().map(|v| v.value.clone()).collect();
        let cx = self.cx();
        let child = cx.child(&[]);
        let r = child.with_outer(Rc::new(values), || {
            args.iter()
                .map(|e| eval(e, &[], &child))
                .collect::<Result<Vec<Value>>>()
        });
        self.cx()
            .notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        let out = call_procedure(&self.cx(), &f, r?, self.atomic)?;
        if let Some(row) = out {
            let cols: Vec<OutCol> = f
                .out_cols
                .iter()
                .map(|(n, t)| OutCol::new(n.clone(), t.clone()))
                .collect();
            // (exec_move_row of the row into the arguments' variables, a value each: a composite one is a value too, not a
            // row to take apart.)
            for ((t, v), c) in targets.iter().zip(row).zip(&cols) {
                let p = self.place(t)?.0;
                self.put(&p, v, &c.ty)?;
            }
        }
        Ok(())
    }

    // ── cursors ──

    /// The portal a cursor variable names.
    fn portal(&self, var: &str) -> Result<String> {
        let slot = self.lookup(var).ok_or_else(|| {
            Error::new(
                code::SYNTAX_ERROR,
                format!("\"{var}\" is not a known variable"),
            )
        })?;
        match &self.vars[slot].value {
            Value::Null => Err(Error::new(
                code::NULL_VALUE_NOT_ALLOWED,
                format!("cursor variable \"{var}\" is null"),
            )),
            v => Ok(format_value(v, &DataType::Text, self.cx().fmt())),
        }
    }

    fn next_portal(&self) -> String {
        let n = self.cx().sess.portal_seq.get() + 1;
        self.cx().sess.portal_seq.set(n);
        format!("<unnamed portal {n}>")
    }

    /// OPEN: run the cursor's query and register its rows as a portal. Returns the portal name
    /// (also stored in the variable).
    fn open_cursor(&mut self, var: &str, scroll: Option<bool>, src: &OpenSrc) -> Result<String> {
        let slot = self.lookup(var).ok_or_else(|| {
            Error::new(
                code::SYNTAX_ERROR,
                format!("\"{var}\" is not a known variable"),
            )
        })?;
        let def = self.cursor_defs.get(&slot).cloned();
        // A null variable gets a fresh portal name once the query is open.
        let named = match &self.vars[slot].value {
            Value::Null => None,
            v => Some(format_value(v, &DataType::Text, self.cx().fmt())),
        };
        if let Some(name) = &named
            && self.cx().sess.cursors.borrow().contains_key(name)
        {
            return Err(Error::new(
                code::DUPLICATE_CURSOR,
                format!("cursor \"{name}\" already in use"),
            ));
        }
        let (rows, cols, keyed, text, backward) = match (src, &def) {
            (OpenSrc::Bound(args), Some((query, params, _))) => {
                // The parser checked the arguments and put them in parameter order.
                let (query, params) = (query.clone(), params.clone());
                let mut values = Vec::with_capacity(params.len());
                // (read_cursor_args evaluates them as one `SELECT a AS p1, b AS p2`, which an
                // error's CONTEXT quotes.)
                let combined = params
                    .iter()
                    .zip(args)
                    .map(|((p, ..), (_, e))| {
                        format!("{} AS {}", e.text, crate::catalog::quote_ident(p))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                for ((_, ty, domain), (_, e)) in params.iter().zip(args) {
                    let (v, _) = self.eval(e, Some(ty)).map_err(|mut err| {
                        if let Some(c) = &err.context {
                            let one = format!("PL/pgSQL expression \"{}\"", e.text);
                            let all = format!("PL/pgSQL expression \"{combined}\"");
                            err.context = Some(c.replacen(&one, &all, 1).into());
                        }
                        err
                    })?;
                    let check = match *domain {
                        Some(d) => Binder::new(&self.cx(), Vec::new()).domain_coerce(d)?,
                        None => None,
                    };
                    if let Some(dc) = &check {
                        dc.check(&v, &self.cx())?;
                    }
                    values.push((v, ty.clone(), check));
                }
                let (scope, nvars) = (self.scope.len(), self.vars.len());
                for ((p, ..), v) in params.iter().zip(values) {
                    let (v, ty, check) = v;
                    let slot = self.push_var(p, ty, v);
                    self.vars[slot].domain = check;
                }
                let r = self.cursor_query(&query);
                self.scope.truncate(scope);
                self.vars.truncate(nvars);
                r?
            }
            (OpenSrc::Bound(_), None) => {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!("cursor \"{var}\" is not a bound cursor"),
                ));
            }
            (_, Some(_)) => {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!("cursor \"{var}\" is already bound to a query"),
                ));
            }
            (OpenSrc::Query(q), None) => self.cursor_query(q)?,
            (OpenSrc::Execute(q, using), None) => self.execute_cursor(q, using)?,
        };
        // (exec_check_assignable: a NULL variable is given the portal's name.)
        if named.is_none() && self.vars[slot].constant {
            return Err(Error::new(
                "22005",
                format!("variable \"{}\" is declared CONSTANT", self.vars[slot].name),
            ));
        }
        let name = named.unwrap_or_else(|| self.next_portal());
        let scroll = scroll.or(def.and_then(|d| d.2)).unwrap_or(backward);
        let now = crate::session::Session::now();
        let mut c = match rows {
            Ok(lazy) => {
                let lazy = lazy.for_cursor(&self.cx(), scroll)?;
                crate::session::cursor::Cursor::new_lazy(cols, lazy, keyed, false, scroll, text, now)
            }
            Err(rows) => {
                crate::session::cursor::Cursor::new(cols, rows, keyed, false, scroll, text, now)
            }
        };
        c.subxact = self.cx().txn.borrow().subtxn_depth();
        self.cx().sess.cursors.borrow_mut().insert(name.clone(), c);
        self.vars[slot].value = Value::Text(name.as_str().into());
        Ok(name)
    }

    /// OPEN FOR EXECUTE: the query string's query, started as `cursor_query`'s (its rows
    /// when it is a FROM-less SELECT).
    #[allow(clippy::type_complexity)]
    fn execute_cursor(
        &mut self,
        q: &PlExpr,
        using: &[PlExpr],
    ) -> Result<(
        std::result::Result<crate::session::cursor::Lazy, Vec<Row>>,
        Vec<OutCol>,
        Option<u32>,
        String,
        bool,
    )> {
        let Some(sql) = self.eval_text(q)? else {
            return Err(Error::new(
                code::NULL_VALUE_NOT_ALLOWED,
                "query string argument of EXECUTE is null",
            ));
        };
        self.last_sql = Some(sql.clone());
        let mut vals = Vec::new();
        let mut types = Vec::new();
        for u in using {
            let (v, t) = self.eval(u, None)?;
            vals.push(v);
            types.push(if t == DataType::Unknown {
                DataType::Text
            } else {
                t
            });
        }
        self.last_using = vals.iter().cloned().zip(types.iter().cloned()).collect();
        let sess = self.cx().sess;
        let frame = || Frame::Query {
            kind: "SQL statement",
            text: sql.clone(),
            shift: 0,
        };
        let ctx = &self.cx();
        let stmts = sess.framed(frame(), |_| {
            let stmts = parse_spi(ctx, &sql)?;
            if stmts.len() > 1 {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    "cannot insert multiple commands into a prepared statement",
                ));
            }
            Ok(stmts)
        })?;
        let not_query = |sql: &str| {
            Error::new(
                code::INVALID_CURSOR_DEFINITION,
                format!(
                    "cannot open {} query as cursor",
                    sql.split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_uppercase()
                ),
            )
        };
        let Some(node) = stmts.into_iter().next().and_then(|s| s.stmt) else {
            return Err(not_query(&sql));
        };
        let cx = self.cx();
        let child = cx.child(&vals);
        let r = (|| {
            let bind = |ctx: &ExecCtx| {
                let mut b = Binder::new(ctx, types.clone()).of_trigger();
                // (A plan made for this run: custom over the USING values, choose_custom_plan.)
                b.param_consts = !vals.is_empty();
                sess.framed(frame(), |_| bind_node(&mut b, (*node).clone(), To::Own))
            };
            let compiled = crate::sql::binder::perms::locked(&child, bind(&child)?, Compiled::perms, bind)?;
            cursor_plan(&child, &compiled)?;
            if self.read_only {
                sess.framed(frame(), |_| self.check_read_only(&compiled))?;
            }
            let Compiled::Query {
                plan,
                cols,
                simple,
                coerce,
                perms,
                select: true,
                ..
            } = compiled
            else {
                return Err(not_query(&sql));
            };
            crate::sql::binder::perms::check(&perms, &child)?;
            let backward = crate::session::cursor::scrollable(&plan);
            if let Some(exprs) = simple {
                let row = exprs
                    .iter()
                    .map(|e| eval(e, &[], &child))
                    .collect::<Result<Row>>()?;
                return Ok((Err(vec![row]), cols, None, sql.clone(), backward));
            }
            let (run, table) = match crate::session::cursor::keyed_plan(&plan) {
                Some((p, t)) => (Arc::new(p), Some(t)),
                None => (plan, None),
            };
            let lazy = crate::session::cursor::Lazy::new(
                &self.cx(),
                run,
                Rc::new(Vec::new()),
                coerce,
                self.cx().child(&[]).keep(),
            )
            .in_routine(&self.cx())?
            .allowed(&perms)
            .with_params(vals.clone());
            Ok((Ok(lazy), cols, table, sql.clone(), backward))
        })();
        self.cx()
            .notices
            .borrow_mut()
            .extend(child.notices.borrow_mut().drain(..));
        r
    }

    /// A cursor's query: started, to run as its rows are fetched (Ok), or its rows when it
    /// runs at once (Err: a FROM-less SELECT, or one writing), with storage keys when simply
    /// updatable; and whether its plan could scan backward (the default for SCROLL).
    #[allow(clippy::type_complexity)]
    fn cursor_query(
        &mut self,
        q: &PlExpr,
    ) -> Result<(
        std::result::Result<crate::session::cursor::Lazy, Vec<Row>>,
        Vec<OutCol>,
        Option<u32>,
        String,
        bool,
    )> {
        let c = self.compile(q, true, To::Own)?;
        cursor_plan(&self.cx(), &c)?;
        if self.read_only {
            self.spi("SQL statement", &q.text, 0, |me| me.check_read_only(&c))?;
        }
        let Compiled::Query {
            plan,
            cols,
            select: true,
            simple,
            ..
        } = &*c
        else {
            return Err(Error::new(
                code::INVALID_CURSOR_DEFINITION,
                format!(
                    "cannot open {} query as cursor",
                    q.text
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_uppercase()
                ),
            ));
        };
        let cols = cols.clone();
        let keyed = if simple.is_none() {
            crate::session::cursor::keyed_plan(plan)
        } else {
            None
        };
        let backward = crate::session::cursor::scrollable(plan);
        let (run, table) = match keyed {
            Some((p, t)) => (Arc::new(p), Some(t)),
            None => (plan.clone(), None),
        };
        if simple.is_some() && table.is_none() {
            let rows = self.run_plan(&c, Some(&run))?.0;
            return Ok((Err(rows), cols, table, q.text.clone(), backward));
        }
        let Compiled::Query { coerce, perms, .. } = &*c else {
            unreachable!()
        };
        crate::sql::binder::perms::check(perms, &self.cx())?;
        let values: Vec<Value> = self.vars.iter().map(|v| v.value.clone()).collect();
        let lazy = crate::session::cursor::Lazy::new(
            &self.cx(),
            run,
            Rc::new(values),
            coerce.clone(),
            self.cx().child(&[]).keep(),
        )
        .in_routine(&self.cx())?
        .allowed(perms);
        Ok((Ok(lazy), cols, table, q.text.clone(), backward))
    }

    fn raise(&mut self, r: &Raise) -> Result<()> {
        if r.condition.is_none()
            && r.message.is_none()
            && r.options.is_empty()
            && r.level == RaiseLevel::Exception
        {
            return match self.errors.last() {
                Some(e) => Err(e.clone()),
                None => Err(Error::new(
                    "0Z002",
                    "RAISE without parameters cannot be used outside an exception handler",
                )),
            };
        }
        let mut message = match &r.message {
            Some(fmt) => {
                let mut args = Vec::new();
                for p in &r.params {
                    let (v, ty) = self.eval(p, None)?;
                    args.push(if v.is_null() {
                        "<NULL>".to_string()
                    } else {
                        format_value(&v, &ty, self.cx().fmt())
                    });
                }
                Some(format_raise(fmt, &args))
            }
            None => None,
        };
        // The condition names the code; its name (or SQLSTATE) is the default message.
        let (mut errcode, default_message): (Option<String>, Option<String>) = match &r.condition {
            Some(Condition::Name(n)) => (
                Some(condition_code(n).unwrap_or("P0001").to_string()),
                Some(n.clone()),
            ),
            Some(Condition::SqlState(s)) => (Some(s.clone()), Some(s.clone())),
            None => (None, None),
        };
        let (mut detail, mut hint) = (None, None);
        let mut objects = crate::error::Objects::default();
        for (name, e) in &r.options {
            let Some(v) = self.eval_text(e)? else {
                return Err(Error::new(
                    code::NULL_VALUE_NOT_ALLOWED,
                    "RAISE statement option cannot be null",
                ));
            };
            let slot = match name.as_str() {
                "message" => &mut message,
                "detail" => &mut detail,
                "hint" => &mut hint,
                "column" => &mut objects.column,
                "constraint" => &mut objects.constraint,
                "datatype" => &mut objects.datatype,
                "table" => &mut objects.table,
                "schema" => &mut objects.schema,
                "errcode" => {
                    if errcode.is_some() {
                        return Err(Error::new(
                            code::SYNTAX_ERROR,
                            "RAISE option already specified: ERRCODE",
                        ));
                    }
                    errcode = Some(
                        if v.len() == 5
                            && v.bytes()
                                .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
                        {
                            v
                        } else {
                            match condition_code(&v) {
                                Some(c) => c.to_string(),
                                None => {
                                    return Err(Error::new(
                                        code::UNDEFINED_OBJECT,
                                        format!("unrecognized exception condition \"{v}\""),
                                    ));
                                }
                            }
                        },
                    );
                    continue;
                }
                _ => continue,
            };
            if slot.is_some() {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!("RAISE option already specified: {}", name.to_uppercase()),
                ));
            }
            *slot = Some(v);
        }
        if message.is_none() {
            message = default_message;
        }
        let default_code = match r.level {
            RaiseLevel::Exception => "P0001",
            RaiseLevel::Warning => "01000",
            _ => "00000",
        };
        let code = intern(errcode.as_deref().unwrap_or(default_code));
        let message = message.unwrap_or_else(|| {
            if errcode.is_some() {
                code.to_string()
            } else {
                String::new()
            }
        });
        let mut e = Error::new(code, message);
        e.detail = detail;
        e.hint = hint.map(String::into_boxed_str);
        if objects != crate::error::Objects::default() {
            e.objects = Some(Box::new(objects));
        }
        let mut e = e.routine("exec_stmt_raise");
        if r.level == RaiseLevel::Exception {
            return Err(e);
        }
        let (severity, rank) = match r.level {
            RaiseLevel::Debug => (crate::error::Severity::Debug, 4),
            RaiseLevel::Log => (crate::error::Severity::Log, 5),
            RaiseLevel::Info => (crate::error::Severity::Info, 100),
            RaiseLevel::Notice => (crate::error::Severity::Notice, 6),
            RaiseLevel::Warning => (crate::error::Severity::Warning, 7),
            RaiseLevel::Exception => unreachable!(),
        };
        let min = self
            .ctx
            .sess
            .settings
            .borrow()
            .get_raw("client_min_messages")
            .unwrap_or_else(|| "notice".into());
        let min_rank = match min.as_str() {
            "debug5" => 0,
            "debug4" => 1,
            "debug3" => 2,
            "debug2" => 3,
            "debug1" | "debug" => 4,
            "log" => 5,
            "notice" => 6,
            "warning" => 7,
            _ => 8,
        };
        // (Below client_min_messages it may still go to the server log: `ExecCtx::notice`.)
        if rank >= min_rank || (matches!(severity, crate::error::Severity::Log | crate::error::Severity::Warning) && crate::log::active()) {
            e.severity = severity;
            self.cx().notice(e);
            // (It may have waited for the client, and for long.)
            self.cx().check_now()?;
        }
        Ok(())
    }
}

/// A FROM-less single-level SELECT, whose expressions can be evaluated directly.
fn simple_select(s: &pg_query::protobuf::SelectStmt) -> bool {
    s.from_clause.is_empty()
        && s.where_clause.is_none()
        && s.group_clause.is_empty()
        && s.having_clause.is_none()
        && s.window_clause.is_empty()
        && s.distinct_clause.is_empty()
        && s.sort_clause.is_empty()
        && s.limit_count.is_none()
        && s.limit_offset.is_none()
        && s.with_clause.is_none()
        && s.values_lists.is_empty()
        && s.larg.is_none()
        && s.locking_clause.is_empty()
        && s.into_clause.is_none()
}

/// An assignment's target with the names and subscripts it has, from `AssignTarget::sql`.
fn part_of(sql: &str) -> Result<Box<pg_query::protobuf::ResTarget>> {
    let stmt = crate::sql::parse::parse(sql)?.into_iter().next().and_then(|s| s.stmt?.node);
    if let Some(NodeEnum::UpdateStmt(u)) = stmt
        && let Some(NodeEnum::ResTarget(t)) = u.target_list.into_iter().next().and_then(|n| n.node)
    {
        return Ok(t);
    }
    Err(crate::error::internal("a PL/pgSQL assignment's target"))
}

/// Subscripts of target `t` that name what `s`, the expression, has in its FROM: they become
/// columns of `s` after its own, each named by its number in the result.
fn subscripts_from(b: &Binder, s: &mut pg_query::protobuf::SelectStmt, t: &mut pg_query::protobuf::ResTarget) -> usize {
    use pg_query::NodeRef as R;
    if s.from_clause.is_empty() {
        return 0;
    }
    let mut n = 0;
    for i in &mut t.indirection {
        let Some(NodeEnum::AIndices(i)) = &mut i.node else { continue };
        for x in [&mut i.uidx, &mut i.lidx].into_iter().flatten() {
            let nodes = x.node.as_ref().map(|n| n.nodes()).unwrap_or_default();
            let any = |f: &dyn Fn(&R) -> bool| nodes.iter().any(|(r, ..)| f(r));
            // (No aggregate, window function or set there: they aren't allowed in a target, and one of a
            // sub-select may be the query's own.)
            if !any(&|r| matches!(r, R::ColumnRef(_))) || any(&|r| matches!(r, R::FuncCall(f) if !b.plain_call(f))) {
                continue;
            }
            let name = Node { node: Some(NodeEnum::String(pg_query::protobuf::String { sval: subscript_name(n) })) };
            let location = crate::sql::binder::ast::location(x);
            let col = pg_query::protobuf::ColumnRef { fields: vec![name], location };
            let val = std::mem::replace(&mut **x, Node { node: Some(NodeEnum::ColumnRef(col)) });
            let col = pg_query::protobuf::ResTarget { val: Some(Box::new(val)), location, ..Default::default() };
            s.target_list.push(Node { node: Some(NodeEnum::ResTarget(Box::new(col))) });
            n += 1;
        }
    }
    n
}

fn subscript_name(n: usize) -> String {
    format!("\u{1}{n}")
}

/// `e`, the one value of a PL/pgSQL assignment's expression, as `to` takes it; `part`: a `To::Part`'s
/// target.
fn bind_assigned(b: &mut Binder, e: Expr, to: To, part: Option<&pg_query::protobuf::ResTarget>) -> Result<Expr> {
    let composite = |t: &DataType| matches!(t, DataType::Row(_) | DataType::Record);
    let mismatch = |from: &str| Error::new(code::DATATYPE_MISMATCH, format!("expression is of type {from}"));
    b.pl_assign = true;
    let r = match to {
        // (A composite value goes into a composite variable as it is there: `Interp::assign`.)
        To::Own => Ok(e),
        To::Whole(ty) if e.ty() == *ty || composite(ty) && composite(&e.ty()) => Ok(e),
        To::Whole(ty) => b.coerce_plpgsql(e, ty, &mismatch),
        To::Part { slot, field, ty, names, .. } => (|| {
            let t = part.expect("a part's target");
            let var = pg_query::protobuf::ParamRef { number: slot as i32 + 1, location: t.location };
            let var = b.bind_expr(&Node { node: Some(NodeEnum::ParamRef(var)) })?;
            let base = match field {
                Some(f) => Expr::Field(Box::new(var), f, ty.clone()),
                None => var,
            };
            let clause = std::mem::replace(&mut b.levels[0].clause, crate::sql::binder::Clause::UpdateSet);
            let r = b.assign_path(base, &t.indirection[names - 1..], e, &t.name, t.location);
            b.levels[0].clause = clause;
            r
        })(),
    };
    b.pl_assign = false;
    r
}

/// An assignment's expression is one column.
fn one_source(to: To, n: usize) -> Result<()> {
    if matches!(to, To::Own) || n == 1 {
        return Ok(());
    }
    Err(Error::new(code::SYNTAX_ERROR, format!("assignment source returned {n} columns")))
}

/// Bind the expressions of a simple SELECT; `None` if it needs a full plan after all.
fn bind_simple(b: &mut Binder, s: &pg_query::protobuf::SelectStmt, to: To) -> Result<Option<Compiled>> {
    b.planned_together(
        |b| bind_simple_exprs(b, s, to),
        |c| match c {
            Some(Compiled::Query { simple, .. }) => simple.clone(),
            _ => None,
        },
    )
}

fn bind_simple_exprs(b: &mut Binder, s: &pg_query::protobuf::SelectStmt, to: To) -> Result<Option<Compiled>> {
    let mut exprs = Vec::new();
    let mut cols = Vec::new();
    for t in &s.target_list {
        let Some(NodeEnum::ResTarget(rt)) = t.node.as_ref() else {
            return Ok(None);
        };
        let Some(v) = rt.val.as_deref() else {
            return Ok(None);
        };
        // (`v.*` and `(v).*` are as many columns as v has.)
        let parts = match v.node.as_ref() {
            Some(NodeEnum::ColumnRef(c)) => &c.fields[..],
            Some(NodeEnum::AIndirection(i)) => &i.indirection[..],
            _ => &[],
        };
        if parts.iter().any(|f| matches!(f.node, Some(NodeEnum::AStar(_)))) {
            return Ok(None);
        }
        let e = b.bind_scalar(v, crate::sql::binder::Clause::Select)?;
        let name = if rt.name.is_empty() {
            crate::sql::binder::figure_colname(v)
        } else {
            rt.name.clone()
        };
        exprs.push(e);
        cols.push(name);
    }
    let st = &b.levels[0].st;
    if !st.aggs.is_empty() || !st.srfs.is_empty() || !st.windows.is_empty() {
        b.levels[0].st = Default::default();
        return Ok(None);
    }
    let mut out = Vec::new();
    let mut outcols = Vec::new();
    one_source(to, exprs.len())?;
    for (e, name) in exprs.into_iter().zip(cols) {
        let e = match to {
            To::Whole(_) => bind_assigned(b, e, to, None)?,
            To::Part { sql, .. } => bind_assigned(b, e, to, Some(&*part_of(sql)?))?,
            To::Own if e.ty() == DataType::Unknown => b
                .coerce_assign(e, &DataType::Text, &name)
                .map_err(internal_pos)?,
            To::Own => e,
        };
        let mut col = OutCol::new(name, e.ty());
        col.domain = b.declared_domain(&e);
        outcols.push(col);
        out.push(e);
    }
    // (A sub-select in the subscripts of an assignment's target counts too.)
    let mut in_target = false;
    if matches!(to, To::Part { .. }) {
        out[0].walk(&mut |e| in_target |= matches!(e, Expr::Subquery(s) if s.func.is_none()));
    }
    let simple_expr = s.target_list.len() == 1
        && !in_target
        && !s.target_list.iter().any(|t| {
            t.node.as_ref().is_some_and(|n| {
                n.nodes()
                    .iter()
                    .any(|(x, ..)| matches!(x, pg_query::NodeRef::SubLink(_)))
            })
        });
    b.perms.expressions(&out, &b.cat);
    if b.expanded {
        // (Its sub-selects' partitions are locked with it.)
        let plan = Plan::Project { input: Arc::new(Plan::One), exprs: out.clone() };
        b.perms.add_plan_locks(&plan, &b.cat, true);
    }
    Ok(Some(Compiled::Query {
        plan: Arc::new(Plan::One),
        cols: outcols,
        simple: Some(out),
        coerce: None,
        select: true,
        perms: Arc::new(b.perms.clone()),
        simple_expr,
        depend_update: false,
        uses_vars: b.fn_args_used,
    }))
}

/// Bind a parsed statement for PL/pgSQL use.
fn bind_node(b: &mut Binder, node: Node, to: To) -> Result<Compiled> {
    if let Some(NodeEnum::SelectStmt(s)) = node.node.as_ref()
        && simple_select(s)
        && let Some(c) = bind_simple(b, s, to)?
    {
        return Ok(c);
    }
    let select = matches!(node.node, Some(NodeEnum::SelectStmt(_)));
    // UPDATE pg_depend (an extension's update script's DO block runs one).
    if let Some(NodeEnum::UpdateStmt(u)) = node.node.as_ref()
        && crate::session::ddl::is_pg_depend_update(u)
    {
        let q = crate::session::ddl::depend_update_query(u)?;
        let bq = b.bind_statement(&q)?;
        return Ok(Compiled::Query {
            plan: bq.plan.clone(),
            cols: Vec::new(),
            simple: None,
            coerce: None,
            select: false,
            perms: Arc::new(Default::default()),
            simple_expr: false,
            depend_update: true,
            uses_vars: false,
        });
    }
    // A superuser's UPDATE of pg_class / pg_database / pg_constraint (ActiveRecord's EXECUTE
    // of `UPDATE pg_catalog.pg_constraint SET convalidated = false ...`): as it runs alone.
    if let Some(NodeEnum::UpdateStmt(u)) = node.node.as_ref()
        && crate::session::ddl::is_pg_class_update(u)
    {
        return Ok(Compiled::Utility(Box::new(node)));
    }
    match node.node {
        Some(NodeEnum::SelectStmt(ref s)) if s.into_clause.is_some() => {
            Ok(Compiled::Utility(Box::new(node)))
        }
        Some(NodeEnum::SelectStmt(_))
        | Some(NodeEnum::InsertStmt(_))
        | Some(NodeEnum::UpdateStmt(_))
        | Some(NodeEnum::DeleteStmt(_))
        | Some(NodeEnum::MergeStmt(_)) => {
            let mut node = node;
            let mut part = match to {
                To::Part { sql, .. } => Some(part_of(sql)?),
                _ => None,
            };
            let own = match (&mut node.node, &mut part) {
                (Some(NodeEnum::SelectStmt(s)), Some(t)) => subscripts_from(b, s, t),
                _ => 0,
            };
            let bq = b.bind_statement(&node)?;
            let simple = match &*bq.plan {
                Plan::Project { input, exprs } if matches!(**input, Plan::One) => {
                    Some(exprs.clone())
                }
                _ => None,
            };
            let mut cols = bq.cols.to_vec();
            let subscripts = cols.split_off(cols.len() - own);
            one_source(to, cols.len())?;
            let mut perms = bq.perms.clone();
            let coerce = match to {
                To::Own => None,
                To::Whole(_) | To::Part { .. } => {
                    // (What the target names of the expression's FROM are columns of the result.)
                    let col = |(i, c): (usize, OutCol)| crate::sql::binder::ScopeCol {
                        name: subscript_name(i),
                        expr: Expr::Col(1 + i, c.ty),
                        hidden: false,
                        merged: false,
                        table: 0,
                        attnum: 0,
                        collation: None,
                        src: None,
                        renamed: false,
                        rowtype_col: None,
                        domain: None,
                        opaque_record: false,
                    };
                    let rel = crate::sql::binder::ScopeRel { cols: subscripts.into_iter().enumerate().map(col).collect(), ..Default::default() };
                    b.levels[0].scope = crate::sql::binder::Scope { rels: vec![rel] };
                    let e = bind_assigned(b, Expr::Col(0, cols[0].ty.clone()), to, part.as_deref())?;
                    cols[0].ty = e.ty();
                    // (What a sub-select in a subscript reads is the statement's too.)
                    let mut p = b.perms.clone();
                    let whole = Plan::Project { input: bq.plan.clone(), exprs: vec![e.clone()] };
                    p.add_plan_locks(&whole, &b.cat, b.expanded);
                    perms = Arc::new(p);
                    Some(vec![e])
                }
            };
            Ok(Compiled::Query {
                plan: bq.plan.clone(),
                cols,
                simple,
                coerce,
                select,
                perms,
                simple_expr: false,
                depend_update: false,
                uses_vars: b.fn_args_used,
            })
        }
        _ => Ok(Compiled::Utility(Box::new(node))),
    }
}

/// Parse SQL handed to SPI (a function's statement, EXECUTE's string) as the scanner reads it
/// under the current settings; its warnings are notices of what is running.
pub fn parse_spi(ctx: &ExecCtx, sql: &str) -> Result<Vec<pg_query::protobuf::RawStmt>> {
    let r = crate::sql::parse::parse_live(sql);
    for w in crate::sql::scs::take_warnings() {
        ctx.notice(w);
    }
    r.map(|(_, s)| s)
}

/// What the binder sees of PL/pgSQL variables: (one argument per slot, `label.name`
/// names, `ALIAS FOR` names, composite variables an inner one hides).
type Signature = (
    Vec<(Option<String>, DataType)>,
    Vec<(String, String, usize)>,
    Vec<(String, usize)>,
    Vec<(String, usize)>,
);

/// A query string run the way a C function runs one through an SPI cursor (ts_stat,
/// ts_rewrite): its rows and columns. Only a query that returns rows can be opened.
/// `read_only`: SPI's, under which the query may not lock rows or write in its WITH.
pub fn spi_query(ctx: &ExecCtx, sql: &str, read_only: bool) -> Result<(Vec<Row>, Vec<OutCol>)> {
    let stmts = parse_spi(ctx, sql)?;
    if stmts.len() > 1 {
        return Err(Error::new(
            code::SYNTAX_ERROR,
            "cannot insert multiple commands into a prepared statement",
        ));
    }
    let Some(node) = stmts.into_iter().next().and_then(|s| s.stmt) else {
        return Err(Error::new(
            code::INVALID_CURSOR_DEFINITION,
            "cannot open empty query as cursor",
        ));
    };
    if !matches!(node.node, Some(NodeEnum::SelectStmt(ref s)) if s.into_clause.is_none()) {
        let tag = node
            .node
            .as_ref()
            .map_or("???".into(), crate::session::cmdtag::command_tag);
        return Err(Error::new(
            code::INVALID_CURSOR_DEFINITION,
            format!("cannot open {tag} query as cursor"),
        ));
    }
    let child = ctx.child(&[]);
    let r = (|| {
        let bind = |ctx: &ExecCtx| Binder::new(ctx, Vec::new()).bind_statement(&node);
        let bq = crate::sql::binder::perms::locked(&child, bind(&child)?, |b| &b.perms, bind)?;
        if read_only && let Some(tag) = bq.perms.not_read_only() {
            return Err(crate::session::cmdtag::not_allowed(tag));
        }
        crate::sql::binder::perms::check(&bq.perms, &child)?;
        Ok((child.routine_command(|| collect(&bq.plan, &child, None))?, bq.cols.to_vec()))
    })();
    ctx.notices
        .borrow_mut()
        .extend(child.notices.borrow_mut().drain(..));
    r
}

/// A system view's query, run as its owner would (no privilege checks) with only pg_catalog
/// on the search path: its rows and columns.
pub fn system_query(ctx: &ExecCtx, sql: &str) -> Result<(Vec<Row>, Vec<OutCol>)> {
    let stmts = crate::sql::parse::parse(sql)?;
    let Some(node) = stmts.into_iter().next().and_then(|s| s.stmt) else {
        return Err(crate::error::internal("empty system view"));
    };
    // (Its names resolved under pg_catalog alone; run under the session's path, as the
    // view runs in a query: pg_get_triggerdef and the other printers qualify by it.)
    let mut child = ctx.child(&[]);
    child.search_path = crate::catalog::names::SearchPath::engine(["pg_catalog".to_string()]);
    let run = ctx.child(&[]);
    let r = (|| {
        let mut b = Binder::new(&child, Vec::new());
        let bq = b.bind_statement(&node)?;
        Ok((collect(&bq.plan, &run, None)?, bq.cols.to_vec()))
    })();
    for c in [&child, &run] {
        ctx.notices.borrow_mut().extend(c.notices.borrow_mut().drain(..));
    }
    r
}

/// The body of a DO statement.
pub fn do_body(d: &pg_query::protobuf::DoStmt) -> Result<String> {
    let mut body = None;
    for a in &d.args {
        if let Some(NodeEnum::DefElem(de)) = a.node.as_ref() {
            match de.defname.as_str() {
                "as" => {
                    if let Some(NodeEnum::String(s)) =
                        de.arg.as_deref().and_then(|n| n.node.as_ref())
                    {
                        body = Some(s.sval.clone());
                    }
                }
                "language" => {
                    if let Some(NodeEnum::String(s)) =
                        de.arg.as_deref().and_then(|n| n.node.as_ref())
                        && s.sval.to_lowercase() != "plpgsql"
                    {
                        return Err(Error::new(
                            code::UNDEFINED_OBJECT,
                            format!("language \"{}\" does not exist", s.sval),
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    body.ok_or_else(|| Error::new(code::SYNTAX_ERROR, "no inline code specified"))
}

fn matches_condition(c: &Condition, code: &str) -> bool {
    let catches = |target: &str| {
        if target.ends_with("000") { code.get(..2) == target.get(..2) } else { code == target }
    };
    match c {
        Condition::Name(n) if n == "others" => code != "57014" && code != "P0004",
        // (Every code of that name: plpgsql_parse_err_condition.)
        Condition::Name(n) => conditions::CONDITIONS.iter().any(|(name, c)| name == n && catches(c)),
        Condition::SqlState(s) => catches(s),
    }
}

/// The code RAISE gives condition `name`: the first of that name (plpgsql_recognize_err_condition).
pub fn condition_code(name: &str) -> Option<&'static str> {
    conditions::CONDITIONS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

/// SQLSTATEs as `&'static str`: known codes come from the table; others are interned once.
pub(crate) fn intern_sqlstate(code: &str) -> &'static str {
    intern(code)
}

fn intern(code: &str) -> &'static str {
    if let Some((_, c)) = conditions::CONDITIONS.iter().find(|(_, c)| *c == code) {
        return c;
    }
    static CODES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut set = CODES
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap();
    if let Some(c) = set.get(code) {
        return c;
    }
    let leaked: &'static str = Box::leak(code.to_string().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// RAISE format: `%` takes the next argument, `%%` is a literal percent.
fn format_raise(fmt: &str, args: &[String]) -> String {
    let mut out = String::new();
    let mut it = fmt.chars().peekable();
    let mut i = 0;
    while let Some(c) = it.next() {
        if c == '%' {
            if it.peek() == Some(&'%') {
                it.next();
                out.push('%');
            } else {
                if let Some(a) = args.get(i) {
                    out.push_str(a);
                }
                i += 1;
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn no_cursor(name: &str) -> Error {
    Error::new(
        code::INVALID_CURSOR_NAME,
        format!("cursor \"{name}\" does not exist"),
    )
}

/// A parameter's value as `print_strict_params` shows it: quoted, or NULL.
fn quoted_param(v: &Value, ty: &DataType, ctx: &ExecCtx) -> String {
    if matches!(v, Value::Null) {
        return "NULL".into();
    }
    let s = format_value(v, ty, ctx.fmt());
    format!("'{}'", s.replace('\'', "''"))
}

/// How a dynamic query string is run.
#[derive(Clone, Copy)]
enum Dynamic {
    /// EXECUTE.
    Command,
    /// FOR ... IN EXECUTE, through a portal.
    Cursor,
    /// RETURN QUERY EXECUTE (`must_return_tuples`).
    Tuples,
}

/// Whether a statement has a result (`plansource->resultDesc`).
fn returns_tuples(ctx: &ExecCtx, c: &Compiled) -> bool {
    let n = match c {
        Compiled::Query { cols, select, .. } => return *select || !cols.is_empty(),
        Compiled::Utility(n) => n.node.as_ref(),
    };
    match n {
        Some(NodeEnum::VariableShowStmt(_) | NodeEnum::ExplainStmt(_) | NodeEnum::ExecuteStmt(_)) => true,
        Some(NodeEnum::FetchStmt(f)) => !f.ismove && ctx.sess.cursors.borrow().contains_key(&f.portalname),
        Some(NodeEnum::CallStmt(s)) => s.funccall.as_deref().is_some_and(|f| {
            let name = crate::sql::binder::ast::names(&f.funcname).pop();
            ctx.with_catalog(|cat| cat.functions.values().any(|p| p.procedure && !p.out_cols.is_empty() && Some(&p.name) == name.as_ref()))
        }),
        _ => false,
    }
}

/// Run a utility statement through SPI: nested in what is running (PROCESS_UTILITY_QUERY).
fn spi_utility(ctx: &ExecCtx, n: &NodeEnum) -> Result<()> {
    crate::session::maintain::check_utility(ctx.sess, n)?;
    crate::session::ddl::run_nested(|| {
        // PreventInTransactionBlock (VACUUM, not ANALYZE alone).
        if matches!(n, NodeEnum::VacuumStmt(v) if v.is_vacuumcmd) {
            crate::session::ddl::prevent_in_block("VACUUM")?;
        }
        crate::session::ddl::execute(ctx, n, "").map(|_| ())
    })
}

/// The command a statement is named by in SPI's errors.
fn compiled_tag(c: &Compiled) -> std::borrow::Cow<'static, str> {
    match c {
        Compiled::Query { perms, .. } => perms.command.unwrap_or("SELECT").into(),
        Compiled::Utility(n) => n.node.as_ref().map_or("???".into(), crate::session::cmdtag::command_tag),
    }
}

/// SPI_cursor_open_internal: only a statement returning rows makes a portal.
fn cursor_plan(ctx: &ExecCtx, c: &Compiled) -> Result<()> {
    if returns_tuples(ctx, c) {
        return Ok(());
    }
    Err(Error::new(code::INVALID_CURSOR_DEFINITION, format!("cannot open {} query as cursor", compiled_tag(c))))
}

/// SPI's `must_return_tuples`.
fn must_return_tuples(ctx: &ExecCtx, c: &Compiled) -> Result<()> {
    if returns_tuples(ctx, c) {
        return Ok(());
    }
    Err(Error::new(code::SYNTAX_ERROR, format!("{} query does not return tuples", compiled_tag(c))))
}

/// COPY from or to the client, which SPI refuses before anything else.
fn client_copy(n: &NodeEnum) -> bool {
    matches!(n, NodeEnum::CopyStmt(c) if c.filename.is_empty())
}
