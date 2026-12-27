//! An operator class's comparison function in SQL, bound once for the statement whose values it compares: a sort calls it for
//! every pair, and a call by itself (`plpgsql::call_function_coll`) parses and plans the body each time.

use super::{Catalog, Function};
use crate::exec::ExecCtx;
use crate::sql::binder::{Binder, IMPLICIT_COLLATE, perms};
use crate::sql::expr::{Expr, eval};
use crate::types::{DataType, Value};
use std::cell::RefCell;
use std::sync::Arc;

/// `func` over a row of its two arguments, as `role` finds what its body names by `path` under these settings (their
/// generation). None: it can't be had so.
struct Bound {
    func: u32,
    coll: Option<String>,
    cat: Arc<Catalog>,
    path: super::names::SearchPath,
    role: u32,
    settings: u64,
    expr: Option<Arc<Expr>>,
}

thread_local! {
    static BOUND: RefCell<Vec<Bound>> = const { RefCell::new(Vec::new()) };
}

/// A statement of the client's begins or ends.
pub(crate) fn forget() {
    BOUND.with(|b| {
        if let Ok(mut b) = b.try_borrow_mut() {
            b.clear();
        }
    });
}

/// What `func` says of `a` and `b` under collation `coll` (None: the default), with `ctx`'s search path, settings and role: those of
/// the moment. None where its body isn't one expression or it
/// fails: then the call by itself has the answer, or the error with its place. (Nor in a session of nobody's: the call by itself
/// refuses to run it with the engine's own rights.)
pub(super) fn compare(ctx: &ExecCtx, cat: &Arc<Catalog>, func: &Function, coll: Option<&str>, a: &Value, b: &Value) -> Option<i64> {
    if func.language != "sql" || func.volatility == 'v' || func.security_definer || !func.config.is_empty() || ctx.sess.nobodys() {
        return None;
    }
    // (Its body is its own, as in a call of it: also where a stored definition is bound, and whatever casts the planner goes by.)
    let _open = super::seal::seal(false);
    crate::types::cast::in_world(crate::types::cast::CastWorld::Catalog, || compared(ctx, cat, func, coll, a, b))
}

fn compared(ctx: &ExecCtx, cat: &Arc<Catalog>, func: &Function, coll: Option<&str>, a: &Value, b: &Value) -> Option<i64> {
    let (role, settings) = (ctx.sess.current_role(cat), ctx.fmt().settings);
    let is = |x: &Bound| x.func == func.oid && x.role == role && x.settings == settings && x.coll.as_deref() == coll && Arc::ptr_eq(&x.cat, cat) && x.path == ctx.search_path;
    let known = BOUND.with(|x| x.borrow().iter().find(|x| is(x)).map(|x| x.expr.clone()));
    let expr = known.unwrap_or_else(|| {
        let expr = bind(ctx, func, coll);
        BOUND.with(|x| {
            let mut x = x.borrow_mut();
            // (As many as one statement has, or a loop of functions that change the catalog leaves.)
            if x.len() >= 16 {
                x.clear();
            }
            x.push(Bound { func: func.oid, coll: coll.map(str::to_string), cat: cat.clone(), path: ctx.search_path.clone(), role, settings, expr: expr.clone() });
        });
        expr
    })?;
    eval(&expr, &[a.clone(), b.clone()], ctx).ok()?.as_i64()
}

fn bind(ctx: &ExecCtx, func: &Function, coll: Option<&str>) -> Option<Arc<Expr>> {
    // (Its calls are counted.)
    if ctx.sess.settings.borrow().get_str("track_functions") == Some("all") {
        return None;
    }
    let arg = |(i, (_, t)): (usize, &(Option<String>, DataType))| match coll {
        Some(c) if t.collatable() => Expr::Collate(Box::new(Expr::Col(i, t.clone())), c.into(), IMPLICIT_COLLATE),
        _ => Expr::Col(i, t.clone()),
    };
    let args: Vec<Expr> = func.args.iter().enumerate().map(arg).collect();
    let mut b = Binder::new(ctx, Vec::new());
    let expr = crate::sql::scs::quietly(|| b.support_call(func.oid, args, &DataType::Int4, -1)).ok()?.0;
    perms::check(&b.perms, ctx).ok()?;
    let mut alone = true;
    expr.walk(&mut |x| alone &= !matches!(x, Expr::Subquery(_) | Expr::Param(..) | Expr::Outer(..)));
    alone.then(|| Arc::new(expr))
}
