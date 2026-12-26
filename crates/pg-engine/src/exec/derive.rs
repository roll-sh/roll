//! An index's values, computed again for a reader: a search structure or a size model this engine makes from the
//! rows, where PostgreSQL reads the index's own pages.
//!
//! PostgreSQL's index holds what the writers computed, and reading it runs nothing. Computed a second time, a value
//! may be another one: the owner's function may read a table, a setting or the clock, may have been replaced since,
//! would run as somebody, and says what it says to somebody. So only what is the same whoever computes it, whenever,
//! is (`judge`): the table's columns, and built-in IMMUTABLE functions and operators over built-in types. For any
//! other index there is no structure: every row is read, and the reader's own query computes the expression in its
//! filter or ORDER BY, as the reader. A size comes from the entries stored (btree, hash), or is an estimate.

use super::ExecCtx;
use crate::catalog::{Catalog, FIRST_USER_OID, Index, IndexKey, Table};
use crate::error::Result;
use crate::sql::binder::Binder;
use crate::sql::expr::Expr;
use crate::sql::func::FuncDef;
use crate::sql::plan::BoundIndex;
use crate::types::{DataType, Value};
use std::sync::Arc;

/// An index's expressions, judged.
pub struct Judged {
    /// As they are written, their keys' types with them: no function's body was looked at, and nothing here is
    /// computed.
    written: BoundIndex,
    /// To compute, its keys the same for everybody (None: they may not be).
    keys: Option<Arc<BoundIndex>>,
    /// Its predicate is, too.
    predicate: bool,
    /// What it computes, in a number (`form`).
    form: u64,
}

/// What a session keeps of an index (`SessionState::judged`), for the catalog's version and the generation of its
/// settings: a literal in it is read under them ('2026-07-01 00:00' in the session's TimeZone). (None: it doesn't bind.)
pub type Kept = ((u64, u64), Option<Arc<Judged>>);

/// Index `bix`, of `t`, to compute its keys for a reader (its predicate aside). None: they may be others for others.
pub fn keys_of(t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> Option<Arc<BoundIndex>> {
    judged(t, &bix.index, ctx)?.keys.clone()
}

/// What index `ix` of `t` computes for this session, in a number: a model of it that sessions share is one for those who
/// have the same (0: columns alone).
pub fn form(t: &Table, ix: &Arc<Index>, ctx: &ExecCtx) -> u64 {
    match ix.predicate.is_none() && ix.columns.iter().all(|c| matches!(c.key, IndexKey::Column(_))) {
        true => 0,
        false => judged(t, ix, ctx).map_or(1, |j| j.form),
    }
}

/// Index `ix` judged, once per version of the catalog and of the settings. None: a name in it isn't found.
fn judged(t: &Table, ix: &Arc<Index>, ctx: &ExecCtx) -> Option<Arc<Judged>> {
    let version = (ctx.catalog_version(), ctx.sess.settings.borrow().generation());
    if let Some((v, j)) = ctx.sess.judged.borrow().get(&ix.oid)
        && *v == version
    {
        return j.clone();
    }
    let j = judge(t, ix, ctx, None).map(Arc::new);
    let mut kept = ctx.sess.judged.borrow_mut();
    if kept.len() >= 256 {
        kept.clear();
    }
    kept.insert(ix.oid, (version, j.clone()));
    j
}

/// Whether index `ix` of `t`, both as the catalog `cat` a command is making has them, stores entries whose values may
/// be others another time (`exec::byrow`), so that each row's are to be kept.
pub fn varies(t: &Table, ix: &Arc<Index>, cat: &Arc<Catalog>, ctx: &ExecCtx) -> bool {
    match judge(t, ix, ctx, Some((cat, None))) {
        Some(j) if super::scan::stores_entries(&j.written) => {
            !(j.keys.is_some() && j.predicate && !j.written.keys.iter().chain(&j.written.predicate).any(altered) && reads_alike(t, ix, cat, ctx))
        }
        Some(_) => false,
        None => matches!(ix.method.as_str(), "btree" | "hash"),
    }
}

/// Whether `e` names what a command can alter while it stays the same object, PostgreSQL's own too: a text search
/// configuration or dictionary (ALTER TEXT SEARCH ..).
fn altered(e: &Expr) -> bool {
    let mut found = false;
    e.walk(&mut |x| found |= matches!(x, Expr::Const(_, DataType::Regconfig | DataType::Regdictionary)));
    found
}

/// Whether the literals in index `ix` are the same values under any settings: `ts > '2026-06-01 00:00'` isn't, nor is
/// 'now', '10/10/11' or a time in EST. (They are read again by every statement.)
fn reads_alike(t: &Table, ix: &Arc<Index>, cat: &Arc<Catalog>, ctx: &ExecCtx) -> bool {
    use crate::types::datetime::{DateStyle, TimeZone};
    use crate::types::text::IntervalStyle;
    let under = |zone: i32, style: &str, interval_style: IntervalStyle, abbrevs: &'static str, now: i64| {
        let set = move |f: &mut crate::types::text::FormatCtx| {
            (f.tz, f.date_style, f.interval_style, f.tz_abbrevs, f.clock.now) = (TimeZone::fixed(zone), DateStyle::parse(style), interval_style, abbrevs, now);
        };
        judge(t, ix, ctx, Some((cat, Some(&set)))).filter(|j| j.keys.is_some()).map(|j| j.form)
    };
    let one = under(5 * 3600, "ISO, DMY", IntervalStyle::Postgres, "Default", 0);
    // (The last knows no zone's abbreviation: every one is the settings', by timezone_abbreviations or by the TimeZone's own.)
    one.is_some()
        && one == under(-7 * 3600, "ISO, MDY", IntervalStyle::SqlStandard, "Australia", 86_400_000_000 * 400)
        && one == under(0, "ISO, YMD", IntervalStyle::Postgres, "", 86_400_000_000 * 800)
}

/// A command's catalog, and what to change of the settings its literals are read under.
type Over<'a> = (&'a Arc<Catalog>, Option<&'a dyn Fn(&mut crate::types::text::FormatCtx)>);

/// (`over`: None, the statement's own.)
fn judge(t: &Table, ix: &Arc<Index>, ctx: &ExecCtx, over: Option<Over>) -> Option<Judged> {
    // (What a user made is stored with its schema. A name without one is pg_catalog's, whatever the reader's path.)
    let path: crate::catalog::names::SearchPath = Arc::from(["pg_catalog".to_string()]);
    let mut own = ctx.child_with_path(&[], path.clone());
    if let Some((cat, set)) = over {
        own.fmt.names = Some(Arc::new(crate::catalog::names::CatalogNames::over(cat.clone(), path)));
        if let Some(set) = set {
            set(&mut own.fmt);
        }
    }
    let over = over.map(|o| o.0);
    let t = Arc::new(t.clone());
    let mut b = Binder::new(&own, Vec::new());
    if let Some(cat) = over {
        b.cat = cat.clone();
    }
    b.deparse = true;
    let written = b.bound_index(&t, ix.oid).ok()??;
    let clean = |e: &Expr| {
        let mut ok = true;
        e.walk(&mut |x| ok &= !runs_users(x));
        e.columns().into_iter().for_each(|c| ok &= t.columns.get(c).is_some_and(|c| c.domain.is_none()));
        ok
    };
    let mut j = Judged { keys: None, predicate: false, form: 1, written };
    if j.written.keys.iter().all(clean) {
        // (No function of a user's is in it: binding it looks at none.)
        let mut only = (**ix).clone();
        only.predicate = only.predicate.filter(|_| j.written.predicate.as_ref().is_some_and(clean));
        let mut b = Binder::new(&own, Vec::new());
        let mut cat = (**over.unwrap_or(&b.cat)).clone();
        cat.put_index(only);
        b.cat = Arc::new(cat);
        let bix = b.bound_index(&t, ix.oid).ok()??;
        j.form = {
            use std::hash::Hasher;
            let mut h = std::hash::DefaultHasher::new();
            h.write(format!("{:?}|{:?}", bix.keys, bix.predicate).as_bytes());
            h.finish().max(2)
        };
        j.predicate = bix.predicate.is_some() == j.written.predicate.is_some() && bix.predicate.iter().all(same_for_all);
        if bix.keys.iter().all(same_for_all) {
            j.keys = Some(Arc::new(bix));
        }
    }
    Some(j)
}

/// Whether `e` itself, as written, calls what a user made (or what isn't said to be PostgreSQL's).
fn runs_users(e: &Expr) -> bool {
    match e {
        Expr::Subquery(_) | Expr::CoerceToDomain(..) => true,
        Expr::Call(d, ..) => d.oid >= FIRST_USER_OID,
        _ => false,
    }
}

/// Whether `e` has the same value whoever computes it and whenever: PostgreSQL's own IMMUTABLE functions over its own
/// types, and of the conversions those that read no setting. (What isn't listed isn't.)
fn same_for_all(e: &Expr) -> bool {
    let mut ok = true;
    e.walk(&mut |x| {
        ok &= match x {
            // (A configuration or dictionary of PostgreSQL's, by name: `to_tsvector('english', ..)`.)
            Expr::Const(v, DataType::Regconfig | DataType::Regdictionary) => matches!(v, Value::Oid(o) if *o < FIRST_USER_OID),
            Expr::Const(_, t) => *t == DataType::Unknown || built_in(t),
            Expr::Col(_, t) | Expr::CaseTest(t) | Expr::Coalesce(_, t) | Expr::Case { ty: t, .. } | Expr::Array(_, t) | Expr::Subscript(_, _, t) => built_in(t),
            Expr::Call(d, _, t) => immutable(d) && built_in(t),
            Expr::MinMax(_, _, t, d) | Expr::NullIf(_, _, d, t) => immutable(d) && built_in(t),
            Expr::IsDistinct(_, _, _, d) => immutable(d),
            Expr::InList(_, l, _) => l.iter().all(|x| immutable(&x.1)),
            Expr::ArrayOp { op, .. } => immutable(op),
            Expr::Cast(_, from, to, _) => converts(from, to),
            Expr::And(_) | Expr::Or(_) | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..) | Expr::Collate(..) => true,
            _ => false,
        }
    });
    ok
}

/// IMMUTABLE in PostgreSQL's pg_proc all the same, but these follow the session's TimeZone or timezone_abbreviations:
/// age(timestamptz, timestamptz); timezone(text, timestamptz), (text, timestamp) (a zone may be an abbreviation, the
/// session's own first); date_add, date_subtract with a zone. (`tests/immutable_functions.rs` tries every one.)
const FOLLOW_SETTINGS: [u32; 5] = [1159, 1199, 2069, 6222, 6273];

/// IMMUTABLE in PostgreSQL's pg_proc, and no setting's.
fn immutable(d: &FuncDef) -> bool {
    immutable_oid(d.oid)
}

/// `immutable` of the function's oid.
#[doc(hidden)]
pub fn immutable_oid(oid: u32) -> bool {
    let sigs = crate::catalog::system::builtin_proc_sigs();
    !FOLLOW_SETTINGS.contains(&oid) && sigs.binary_search_by_key(&oid, |s| s.oid).is_ok_and(|i| sigs[i].volatility == 'i')
}

/// A type of PostgreSQL's whose values are what they are: no name of the catalog's, no locale's money, no XML.
fn built_in(t: &DataType) -> bool {
    use DataType as T;
    match t {
        T::Array(e) => built_in(e),
        T::Range(r) | T::Multirange(r) => r.oid < FIRST_USER_OID,
        T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Float4 | T::Float8 | T::Numeric(_) | T::Oid => true,
        T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Char | T::Bytea | T::Bit(_) | T::Varbit(_) => true,
        T::Date | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_) => true,
        T::Uuid | T::Json | T::Jsonb | T::JsonPath | T::Inet | T::Cidr | T::Macaddr | T::Macaddr8 => true,
        T::TsVector | T::TsQuery | T::Point | T::Lseg | T::Path | T::GBox | T::Polygon | T::Line | T::Circle => true,
        _ => false,
    }
}

/// Whether the cast reads no setting: IMMUTABLE, and not one whose text shows extra_float_digits or bytea_output
/// (float8out and byteaout are IMMUTABLE in pg_proc all the same).
#[doc(hidden)]
pub fn converts(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    fn plain_text(t: &DataType) -> bool {
        matches!(t, T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Numeric(_) | T::Oid | T::Uuid | T::Json | T::Jsonb)
            || matches!(t, T::Inet | T::Cidr | T::Macaddr | T::Macaddr8 | T::Bit(_) | T::Varbit(_) | T::Unknown)
            || text(t)
    }
    fn text(t: &DataType) -> bool {
        matches!(t, T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Char)
    }
    if let (T::Array(from), T::Array(to)) = (from, to) {
        return converts(from, to);
    }
    (*from == T::Unknown || built_in(from))
        && built_in(to)
        && crate::sql::expr::cast_immutable(from, to)
        && (!text(to) || plain_text(from))
}

/// What `make` makes of index `bix`'s values of each of `rows` (data key, stored row) of `t`, for a model of its pages
/// (None in one's place: a row a partial index leaves out). None: `make` can't (the rest isn't computed), or they may
/// be others for others.
pub fn values_of<T>(
    t: &Table,
    bix: &BoundIndex,
    rows: &[(Vec<u8>, bytes::Bytes)],
    ctx: &ExecCtx,
    mut make: impl FnMut(Vec<Value>) -> Option<T>,
) -> Result<Option<Vec<Option<T>>>> {
    let judged;
    let bix = match crate::session::maintain::columns_only(bix) {
        true => bix,
        false => match self::judged(t, &bix.index, ctx).filter(|j| j.predicate || j.written.predicate.is_none()).and_then(|j| j.keys.clone()) {
            Some(b) => {
                judged = b;
                &*judged
            }
            None => return Ok(None),
        },
    };
    let mut out = Vec::with_capacity(rows.len());
    for (_, b) in rows {
        ctx.check()?;
        // (A model is a guess at a size: one that can't be made fails no statement. A cancel does.)
        let vals = match super::dml::index_values(bix, &super::scan::decode_table_row(t, b)?, ctx) {
            Err(e) if computing_failed(&e, ctx) => return Ok(None),
            v => v?,
        };
        out.push(match vals {
            None => None,
            Some(vals) => match make(vals) {
                Some(v) => Some(v),
                None => return Ok(None),
            },
        });
    }
    Ok(Some(out))
}

/// Whether `e` is of an index's own function or expression, computed for rows the statement didn't ask for. A cancel, a
/// timeout, a shutdown and no memory or disk are the statement's.
fn computing_failed(e: &crate::error::Error, ctx: &ExecCtx) -> bool {
    match &e.code[..2] {
        "53" | "58" => false,
        "57" | "40" | "XX" => e.context.is_some() && ctx.check_now().is_ok(),
        _ => true,
    }
}

/// The indexes of `t` for a size: `Binder::bound_indexes`, the expressions as written, for their types.
/// PostgreSQL reads a relation's size without looking at them.
pub fn sized_indexes(t: &Arc<Table>, ctx: &ExecCtx) -> Result<Vec<BoundIndex>> {
    let cat = ctx.catalog();
    let mut b = Binder::new(ctx, Vec::new());
    if !cat.table_indexes(t).iter().any(|ix| ix.predicate.is_some() || ix.columns.iter().any(|c| matches!(c.key, IndexKey::Expr(_)))) {
        return b.bound_indexes(t);
    }
    Ok(sized_by(&cat, t, |ix| judged(t, ix, ctx).map(|j| j.written.clone())))
}

/// `t`'s indexes for one of them, bound by `b`: another whose functions name what isn't found doesn't matter.
pub fn indexes_for_one(b: &mut Binder, t: &Arc<Table>, ctx: &ExecCtx) -> Result<Vec<BoundIndex>> {
    if let Ok(v) = b.bound_indexes(t) {
        return Ok(v);
    }
    ctx.check_now()?;
    let cat = b.cat.clone();
    Ok(sized_by(&cat, t, |ix| b.bound_index(t, ix.oid).ok().flatten()))
}

fn sized_by(cat: &Catalog, t: &Table, mut bound: impl FnMut(&Arc<Index>) -> Option<BoundIndex>) -> Vec<BoundIndex> {
    let mut ixs = cat.table_indexes(t);
    // (Those writers keep up, as `bound_indexes` has them.)
    if t.partkey.is_none() {
        ixs.retain(|i| i.valid || !i.not_ready || cat.bpchar_legacy_keys.contains(&i.oid));
    }
    ixs.extend(t.pkey_index.and_then(|p| cat.index(p).cloned()).filter(|p| !ixs.iter().any(|i| i.oid == p.oid)));
    ixs.sort_by_key(|i| (!i.primary, i.oid));
    let of = |ix: Arc<Index>| {
        bound(&ix).unwrap_or_else(|| BoundIndex {
            // (Its keys' types aren't known: what is stored of it says enough for a size.)
            keys: ix.columns.iter().map(|_| Expr::Const(Value::Null, DataType::Text)).collect(),
            predicate: None,
            constraint: None,
            colls: Vec::new(),
            col_list: std::sync::OnceLock::new(),
            as_owner: false,
            index: ix,
        })
    };
    ixs.into_iter().map(of).collect()
}
