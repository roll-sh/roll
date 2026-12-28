//! Declarative partitioning: partition keys (pg_partitioned_table) and partition bounds
//! (pg_class.relpartbound), their canonical order, matching and display.

use crate::error::{Error, Result};
use crate::types::collation::{self, Collation};
use crate::types::hash::{PARTITION_SEED, combine64, hash_bytes_extended, value_hash};
use crate::types::{DataType, Value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::Arc;

/// Whether rows of partitioned table `t` are where an older build's order or hash put them, new ones
/// with them: nothing is pruned by its key (`PartLevel::old_order`), and its partitions' own bounds, as
/// this build reads them, would refuse the rows.
pub fn keeps_old_places(cat: &super::Catalog, t: &super::Table) -> bool {
    cat.partition_old_order.contains(&t.oid) || key_collations(cat, t).iter().flatten().any(|c| c.legacy_hash)
}

/// Whether partitioned table `t` has rows, or takes them, where a build before `persist::PLACES_FORMAT`
/// wouldn't look: by the hash of `KEY_HASH` where the type's changed, or in the order of an operator
/// class such a build didn't follow (`reordered`).
pub fn new_places(cat: &super::Catalog, t: &super::Table) -> bool {
    let Some(key) = &t.partkey else { return false };
    match key.strategy {
        PartStrategy::Hash if key.hash < KEY_HASH => false,
        PartStrategy::Hash => {
            let colls = key_collations(cat, t);
            key.cols.iter().zip(&colls).any(|(k, c)| rehashed(&k.ty, c.as_ref().is_some_and(|c| !c.deterministic)))
        }
        // (One left in the order before is where such a build looks.)
        _ => reordered(cat, t) && !cat.partition_old_order.contains(&t.oid),
    }
}

/// Whether a key column of `t` is `col_reordered`.
pub fn reordered(cat: &super::Catalog, t: &super::Table) -> bool {
    t.partkey.as_ref().is_some_and(|key| (0..key.cols.len()).any(|i| col_reordered(cat, t, i)))
}

/// Whether key column `i` of `t` is ordered by an operator class, and otherwise than builds before
/// `persist::PLACES_FORMAT` ordered it. A comparison function in C those didn't call, but followed the type: not the
/// type's default class, and not citext_pattern_ops where the database's default collation, which citext follows,
/// sorts by bytes, for they are the same then. The type's own function under another name (`type_order_of`) they
/// called under the database's default collation, not under the key's. And for the byte order (`Bytewise`) they took a
/// collation's, which sends a row elsewhere where that isn't the bytes'; in a list only where it finds equal what isn't.
fn col_reordered(cat: &super::Catalog, t: &super::Table, i: usize) -> bool {
    let Some(key) = &t.partkey else { return false };
    let Some(k) = key.cols.get(i) else { return false };
    let by_bytes = |name: &str| crate::types::collation::by_name(cat, name).is_none_or(|c| c.bytewise() && c.deterministic);
    if let Some(now) = citext_as_text(cat, t, i) {
        let equal = || key.strategy == PartStrategy::List && crate::types::collation::by_name(cat, &now).is_none_or(|c| c.deterministic);
        return now != "default" && !(by_bytes(&now) && by_bytes("default")) && !equal();
    }
    if let Some(b) = bytewise(cat, t, i) {
        let c = crate::types::collation::by_name(cat, &b.before(t, k));
        return c.is_some_and(|c| !c.deterministic || key.strategy == PartStrategy::Range && !c.bytewise());
    }
    // (An expression under the collation it derives.)
    let derived = || {
        let (now, was) = (key_collation(t, k), written_collation(t, k));
        let deterministic = |name: &str| crate::types::collation::by_name(cat, name).is_none_or(|c| c.deterministic);
        k.ty.collatable() && !collation::citext(&k.ty) && now != was && !(by_bytes(&now) && by_bytes(&was)) && !(key.strategy == PartStrategy::List && deterministic(&now) && deterministic(&was))
    };
    let Some(f) = cat.btree_support_function(t, i).and_then(|f| cat.functions.get(&f)) else { return key.strategy != PartStrategy::Hash && derived() };
    if f.language == "internal" {
        let name = key_collation(t, k);
        return type_order_of(f) && k.ty.collatable() && name != "default" && !(by_bytes(&name) && by_bytes("default"));
    }
    if let Some(name) = users_collation(cat, t, i) {
        return !(by_bytes(&name) && by_bytes("default"));
    }
    let default = || cat.opclasses.get(&k.class_in(cat, PartStrategy::Range)).is_some_and(|c| c.default);
    let by_bytes = || cat.db_locale.as_ref().is_none_or(|d| d.collation.bytewise());
    f.language == "c" && !default() && !(f.body == "citext_pattern_cmp" && collation::citext(&k.ty) && by_bytes())
}

/// A key column in byte order whatever its collation: by text_pattern_ops, varchar_pattern_ops or bpchar_pattern_ops, or a
/// made class of their comparison function.
enum Bytewise {
    /// The function by its own name.
    Own,
    /// A made function that is it under another name.
    Renamed,
}

impl Bytewise {
    /// The collation builds before `persist::PLACES_FORMAT` ordered key column `k` of `t` by.
    fn before(&self, t: &super::Table, k: &PartKeyCol) -> String {
        match self {
            Bytewise::Own => written_collation(t, k),
            Bytewise::Renamed => "default".into(),
        }
    }
}

/// The collation key column `i` of `t`, a citext, compares its values' text under, by a made class whose function is bttextcmp or
/// bttext_pattern_cmp under another name: not in citext's own order, which folds case. (Builds before `persist::PLACES_FORMAT`:
/// under the database's default one.)
fn citext_as_text(cat: &super::Catalog, t: &super::Table, i: usize) -> Option<String> {
    let k = t.partkey.as_ref()?.cols.get(i).filter(|k| collation::citext(&k.ty))?;
    let f = cat.functions.get(&cat.btree_support_function(t, i)?).filter(|f| f.language == "internal")?;
    match f.body.trim() {
        "bttextcmp" => Some(key_collation(t, k)),
        "bttext_pattern_cmp" => Some("C".into()),
        _ => None,
    }
}

/// The collation, not the database's default one, that the function of key column `i`'s class runs under, one in a user's language.
/// (Builds before `persist::PLACES_FORMAT`: under the default one.)
fn users_collation(cat: &super::Catalog, t: &super::Table, i: usize) -> Option<String> {
    let k = t.partkey.as_ref()?.cols.get(i).filter(|k| k.ty.collatable())?;
    let f = cat.functions.get(&cat.btree_support_function(t, i)?)?;
    Some(key_collation(t, k)).filter(|name| name != "default" && !matches!(f.language.as_str(), "c" | "internal"))
}

/// Whether and how key column `i` of `t` is in byte order by its class.
fn bytewise(cat: &super::Catalog, t: &super::Table, i: usize) -> Option<Bytewise> {
    // bttext_pattern_cmp, btbpchar_pattern_cmp
    const OWN: [u32; 2] = [2166, 2180];
    let f = cat.btree_support_oid(t, i)?;
    if OWN.contains(&f) {
        return Some(Bytewise::Own);
    }
    let made = cat.functions.get(&f).filter(|_| citext_as_text(cat, t, i).is_none())?;
    (made.language == "internal" && matches!(made.body.trim(), "bttext_pattern_cmp" | "btbpchar_pattern_cmp")).then_some(Bytewise::Renamed)
}

/// The key columns of `t` in byte order by their class, whose operators are `~<~` and its like and the type's `=`: the collation
/// that `=` compares under (None: by bytes). Empty where there is none.
#[allow(clippy::type_complexity)]
pub fn pattern_keys(cat: &super::Catalog, t: &super::Table) -> Vec<Option<Option<Arc<Collation>>>> {
    let Some(key) = &t.partkey else { return Vec::new() };
    if !(0..key.cols.len()).any(|i| bytewise(cat, t, i).is_some()) {
        return Vec::new();
    }
    let of = |(i, k): (usize, &PartKeyCol)| {
        bytewise(cat, t, i).map(|_| crate::types::collation::by_name(cat, &key_collation(t, k)).and_then(|c| crate::types::collation::for_strings(c, &k.ty)))
    };
    key.cols.iter().enumerate().map(of).collect()
}

/// For each key column of `t` by a made btree class whose operators aren't simply `<`, `<=`, `=`, `>=`, `>` of its type: which they are,
/// by strategy, each by its oid and its function's (a call names that). Empty where every column goes by those names.
pub fn class_operators(cat: &super::Catalog, t: &super::Table) -> Vec<Option<[(u32, u32); 5]>> {
    const NAMES: [&str; 5] = ["<", "<=", "=", ">=", ">"];
    let Some(key) = t.partkey.as_ref().filter(|k| k.strategy != PartStrategy::Hash) else { return Vec::new() };
    let of = |k: &PartKeyCol| {
        let class = cat.opclasses.get(&k.class_in(cat, key.strategy))?;
        let ops: [u32; 5] = std::array::from_fn(|i| cat.opfamily_member(class.family, class.intype, class.intype, i as i16 + 1));
        let usual = |i: usize| match (cat.operators.get(&ops[i]), crate::sql::func::operator_by_oid(ops[i])) {
            // (An operator of a user's over a built-in type has a name that type's own may have.)
            (Some(o), _) => o.name == NAMES[i] && matches!(o.right, DataType::Base(_)),
            (_, Some(o)) => o.name == NAMES[i],
            _ => false,
        };
        (!(0..5).all(usual)).then(|| ops.map(|o| (o, cat.operators.get(&o).map_or(0, |x| x.func))))
    };
    let v: Vec<_> = key.cols.iter().map(of).collect();
    if v.iter().any(Option::is_some) { v } else { Vec::new() }
}

/// Whether made comparison function `f` is Postgres's own of a string type under another name: the order of a class
/// that has it is the type's, under the key's collation.
fn type_order_of(f: &super::Function) -> bool {
    f.language == "internal" && matches!(f.body.trim(), "bttextcmp" | "bpcharcmp")
}

/// The collation a key column's strings compare under by name: an explicit COLLATE, else the column's or what the expression
/// derives, else the default.
pub fn key_collation(t: &super::Table, k: &PartKeyCol) -> String {
    match &k.expr {
        Some(e) if k.collation.is_none() => expression_collation(t, e),
        // (A name's own is "C", whatever the database's default.)
        _ => said_collation(t, k).unwrap_or_else(|| k.ty.default_collation().unwrap_or("default").into()),
    }
}

/// The COLLATE of key column `k`, else its column's.
fn said_collation(t: &super::Table, k: &PartKeyCol) -> Option<String> {
    let column = || k.col.and_then(|i| t.columns.get(i)).and_then(|c| c.collation.clone());
    k.collation.clone().or_else(column)
}

/// `key_collation` as builds before `persist::PLACES_FORMAT` had it: an expression's and a name's under the default.
fn written_collation(t: &super::Table, k: &PartKeyCol) -> String {
    said_collation(t, k).unwrap_or_else(|| "default".into())
}

/// The collation key expression `def` over `t`'s row derives, as its text says it: a COLLATE in it, else the one collation of its own
/// that the columns in it have, else the default. (CREATE TABLE writes down the expression's where that is another.) What a COLLATE
/// names is what it meant when it was written: the definition's own table says it, and nothing is searched for.
pub fn expression_collation(t: &super::Table, def: &super::Def) -> String {
    use crate::sql::binder::decisions::{Answer, Ask};
    use pg_query::NodeEnum as N;
    let sql = &def.sql;
    let named = |names: Vec<String>| {
        let name = names.last()?.clone();
        // (An older build's definition has no table before the upgrade: only Postgres's own collations can be told by a name then.)
        if !def.uses.is_made() {
            return crate::types::collation::static_by_name(&name).map(crate::types::collation::identity);
        }
        let schema = names.len().checked_sub(2).map(|i| names[i].clone());
        match def.uses.answer(&Ask::Collation { schema, name }).ok()? {
            Answer::User(oid) => Some(crate::types::collation::identity_of(*oid)),
            Answer::Builtin(name, _) => Some(name.clone()),
            _ => None,
        }
    };
    let own = |c: &super::Column| c.collation.clone().or_else(|| c.ty.default_collation().map(str::to_string)).filter(|c| c != "default");
    let default = || "default".to_string();
    if !t.columns.iter().any(|c| own(c).is_some()) && !sql.to_ascii_uppercase().contains("COLLATE") {
        return default();
    }
    let Ok(node) = crate::sql::binder::ast::parse_expr(sql) else { return default() };
    let mut written = None;
    let mut columns = std::collections::BTreeSet::new();
    crate::sql::nodewalk::any(&node, &mut |n| {
        match n.node.as_ref() {
            Some(N::CollateClause(c)) if written.is_none() => written = named(crate::sql::binder::ast::names(&c.collname)),
            Some(N::ColumnRef(c)) => {
                let name = crate::sql::binder::ast::names(&c.fields).last().cloned();
                columns.extend(name.and_then(|n| t.columns.get(t.column_index(&n)?)).and_then(own));
            }
            _ => {}
        }
        false
    });
    written.or_else(|| (columns.len() == 1).then(|| columns.pop_first()).flatten()).unwrap_or_else(default)
}

/// The collations a partition key's columns compare under (`partcollation`): an explicit
/// COLLATE, else the column's, or the order of the column's type (`collation::for_type`); None
/// where values compare as they are.
pub fn key_collations(cat: &super::Catalog, t: &super::Table) -> Vec<Option<Arc<Collation>>> {
    let Some(key) = &t.partkey else {
        return Vec::new();
    };
    let old_order = crate::storage::keys::legacy_index_keys() || cat.partition_old_order.contains(&t.oid);
    let coll = |i: usize, k: &PartKeyCol| {
        // A made btree operator class whose comparison function is a made one: bounds
        // and keys compare by calling it. The type's own under another name is the type's order; and in a table left in
        // the order before, it is the other way round (`col_reordered`).
        if let Some(b) = bytewise(cat, t, i) {
            let before = old_order && col_reordered(cat, t, i);
            let c = crate::types::collation::by_name(cat, &if before { b.before(t, k) } else { "C".into() })?;
            return crate::types::collation::for_strings(c, &k.ty);
        }
        let made = cat.btree_support_function(t, i);
        if let (Some(f), Some(now)) = (made, citext_as_text(cat, t, i)) {
            let before = old_order && col_reordered(cat, t, i);
            return text_comparator(f, crate::types::collation::by_name(cat, if before { "default" } else { &now })?);
        }
        if let (Some(f), Some(name)) = (made, users_collation(cat, t, i)) {
            return match old_order && col_reordered(cat, t, i) {
                true => comparator(f),
                false => comparator_under(f, &name, crate::types::collation::by_name(cat, &name)?.order_oid().unwrap_or(0)),
            };
        }
        let by_type = made.and_then(|f| cat.functions.get(&f)).is_some_and(|f| type_order_of(f));
        let before = old_order && col_reordered(cat, t, i);
        if let Some(f) = made.filter(|_| by_type == before) {
            // (A string's under the default collation, which a clause has to be under to prune.)
            let oid = || crate::types::collation::by_name(cat, "default").and_then(|c| c.order_oid());
            return comparator(f).map(|c| match k.ty.collatable().then(oid).flatten() {
                Some(oid) => {
                    let mut c = (*c).clone();
                    c.oid = oid;
                    Arc::new(c)
                }
                None => c,
            });
        }
        if !k.ty.collatable() {
            // (Enums, composites, arrays and ranges by their own.)
            return (!old_order).then(|| crate::types::collation::for_type(cat, &k.ty)).flatten();
        }
        // (No collation of its own: the database default's.)
        // (An expression's hash stays by the default one: a new table has it written down. A citext's order is under the default one
        // whatever the key's: so its rows have always been placed. 18.6 takes the key's.)
        let name = match () {
            _ if collation::citext(&k.ty) => "default".into(),
            _ if before || key.strategy == PartStrategy::Hash => written_collation(t, k),
            _ => key_collation(t, k),
        };
        let c = crate::types::collation::by_name(cat, &name)?;
        match &k.ty {
            // (bpchar without its trailing spaces; a hash key's hash drops them itself.)
            DataType::Array(_) | DataType::Bpchar(_) if !old_order && key.strategy != PartStrategy::Hash => {
                crate::types::collation::for_strings(c, &k.ty)
            }
            _ => Some(c).filter(|c| !c.bytewise() || !c.deterministic),
        }
    };
    key.cols
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let c = coll(i, k);
            // (Hashed as before: said by the collation, which goes wherever the key is hashed.)
            match key.strategy == PartStrategy::Hash && key.hash < KEY_HASH && rehashed(&k.ty, c.as_ref().is_some_and(|c| !c.deterministic)) {
                true => {
                    let c = c.or_else(|| crate::types::collation::by_name(cat, "C"))?;
                    Some(Arc::new(c.hashed_as_before()))
                }
                false => c,
            }
        })
        .collect()
}

/// Whether the bounds of partitioned table `t`'s partitions are what CREATE TABLE ... PARTITION
/// OF accepts under `colls`: each range's lower bound below its upper one, no two holding one key.
pub fn bounds_agree(cat: &super::Catalog, t: &super::Table, colls: Vec<Option<Arc<Collation>>>) -> bool {
    let _g = under(colls);
    let bounds: Vec<PartBound> =
        cat.partitions(t.oid).into_iter().filter_map(|p| cat.table(p)?.partbound.clone()).collect();
    let mut ranges = Vec::new();
    let mut listed = Vec::new();
    for b in &bounds {
        match b {
            PartBound::Range { from, to } => ranges.push((from, to)),
            PartBound::List(v) => listed.extend(v.iter().filter(|d| !d.0.is_null())),
            _ => {}
        }
    }
    ranges.sort_by(|a, b| range_cmp(a.0, b.0));
    listed.sort_by(|a, b| key_cmp(0, &a.0, &b.0));
    ranges.iter().all(|(from, to)| range_cmp(from, to) == Ordering::Less)
        && ranges.windows(2).all(|w| range_cmp(w[0].1, w[1].0) != Ordering::Greater)
        && listed.windows(2).all(|w| key_cmp(0, &w[0].0, &w[1].0) == Ordering::Less)
}

thread_local! {
    /// The key collations bound and key comparisons follow (see `under`).
    static COLLS: RefCell<Vec<Option<Arc<Collation>>>> = const { RefCell::new(Vec::new()) };
}

/// While the guard lives, bounds and keys compare (and hash) under `colls`, the partition
/// key's collations (`key_collations`).
pub fn under(colls: Vec<Option<Arc<Collation>>>) -> KeyGuard {
    KeyGuard(Some(COLLS.with(|c| c.replace(colls))))
}

pub struct KeyGuard(Option<Vec<Option<Arc<Collation>>>>);

impl Drop for KeyGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            COLLS.with(|c| *c.borrow_mut() = prev);
        }
    }
}

fn key_coll(k: usize) -> Option<Arc<Collation>> {
    COLLS.with(|c| c.borrow().get(k).cloned().flatten())
}

/// The name of the stand-in collation `key_collations` gives a key column a made comparison
/// function orders (the function's oid follows).
const COMPARATOR: &str = "\0comparator:";

/// A stand-in collation naming comparison function `f`.
pub fn comparator(f: u32) -> Option<Arc<Collation>> {
    let def = crate::types::collation::CollationDef {
        oid: 0,
        name: String::new(),
        namespace: 0,
        owner: 0,
        provider: 'c',
        deterministic: true,
        encoding: -1,
        collate: Some("C".into()),
        ctype: Some("C".into()),
        locale: None,
        icu_rules: None,
        version: None,
    };
    let mut c = Collation::open(&def).ok()?;
    c.name = format!("{COMPARATOR}{f}");
    Some(Arc::new(c))
}

/// The stand-in for `f`, Postgres's own comparison of texts under another name, for keys of citext: their text compares, under `c`.
fn text_comparator(f: u32, c: Arc<Collation>) -> Option<Arc<Collation>> {
    let mut s = (*comparator(f)?).clone();
    s.fields = Some(vec![Some(c)].into());
    Some(Arc::new(s))
}

/// The stand-in for `f` called under the collation named `name`, whose `order_oid` is `oid` (0: it sorts by bytes).
pub fn comparator_under(f: u32, name: &str, oid: u32) -> Option<Arc<Collation>> {
    let mut s = (*comparator(f)?).clone();
    s.name = format!("{COMPARATOR}{f}@{name}");
    s.oid = oid;
    Some(Arc::new(s))
}

/// What stand-in `c` names: its function, and the rest (`:` and an operator, `@` and a collation).
fn stand_in(c: &Collation) -> Option<(u32, &str)> {
    let rest = c.name.strip_prefix(COMPARATOR)?;
    let n = rest.find(|x: char| !x.is_ascii_digit()).unwrap_or(rest.len());
    Some((rest[..n].parse().ok()?, &rest[n..]))
}

thread_local! {
    /// The error a comparison function raised where nothing can fail (a sort): what it was asked for
    /// fails with it (`compared`).
    static FAILED: std::cell::Cell<Option<Box<Error>>> = const { std::cell::Cell::new(None) };
}

/// What comes of `r`, which may have compared by a made operator class's function: the error that
/// raised, if it did. Whatever `r` says then rests on another order.
#[inline]
pub fn compared<T>(r: Result<T>) -> Result<T> {
    match FAILED.take() {
        None => r,
        Some(e) => Err(*e),
    }
}

/// Run `f`, a function's body or a session's command, with no failed comparison of its caller's, and leaving none.
#[inline]
pub fn apart<T>(f: impl FnOnce() -> T) -> T {
    let outer = FAILED.take();
    let r = f();
    FAILED.set(outer);
    r
}

fn failed(e: Error) {
    let first = FAILED.take();
    FAILED.set(first.or_else(|| Some(Box::new(e))));
}

/// Call comparison function `f` on two values (with the running statement's context); None when it
/// can't be. Under collation `coll` (None: the default). Its error is `compared`'s, and it isn't called again before.
fn call_comparator(f: u32, coll: Option<&str>, a: &Value, b: &Value) -> Option<Ordering> {
    let first = FAILED.take();
    if first.is_some() {
        FAILED.set(first);
        return None;
    }
    crate::session::current::with_moment(|ctx| {
        let cat = ctx.catalog();
        let func = cat.functions.get(&f)?.clone();
        // (An internal function under another name for a type of an extension's, as isn's classes have: Postgres's
        // own order of the values.)
        if func.language == "internal" && func.args.iter().any(|a| matches!(a.1, DataType::Base(_)) && !collation::citext(&a.1)) {
            return Some(a.cmp_total(b));
        }
        if let Some(v) = super::sqlcmp::compare(ctx, &cat, &func, coll, a, b) {
            return Some(v.cmp(&0));
        }
        let called = match func.language == "c" {
            true => {
                let types: Vec<DataType> = func.args.iter().map(|x| x.1.clone()).collect();
                let coll = coll.and_then(|n| collation::by_name(&cat, n));
                crate::ext::call_native(ctx, &func, &[a.clone(), b.clone()], &types, coll.as_deref())
                    .unwrap_or_else(|| Err(crate::error::internal(format!("function {} has no code", func.name))))
                    .map(|v| v.as_i64())
            }
            false => crate::plpgsql::call_function_coll(ctx, &func, vec![a.clone(), b.clone()], coll).map(|rows| rows.first().and_then(|r| r.first()?.as_i64())),
        };
        match called {
            Ok(Some(v)) => return Some(v.cmp(&0)),
            // (FunctionCall2Coll's.)
            Ok(None) => failed(crate::error::internal(format!("function {f} returned NULL"))),
            Err(e) => failed(e),
        }
        None
    })
    .flatten()
}

/// The hash a made operator class's function gives, asked for where nothing can fail.
pub fn hashed(r: Result<Value>) -> Option<Value> {
    r.map_err(failed).ok()
}

fn text(v: &Value) -> Option<std::borrow::Cow<'_, str>> {
    match v {
        Value::Text(s) => Some(s.as_ref().into()),
        Value::Ext(crate::ext::types::CITEXT, b) => Some(String::from_utf8_lossy(b)),
        _ => None,
    }
}

/// Two non-null values compared by the comparison function a `comparator` stand-in
/// collation names; None when `c` isn't one (or the function can't be called).
pub fn comparator_cmp(c: &Collation, a: &Value, b: &Value) -> Option<Ordering> {
    let (f, rest) = stand_in(c)?;
    if let Some([Some(under)]) = c.fields.as_deref()
        && let (Some(a), Some(b)) = (text(a), text(b))
    {
        return Some(under.cmp(&a, &b));
    }
    call_comparator(f, rest.strip_prefix('@'), a, b)
}

/// The name of the collation a `comparator_under` stand-in calls its function under. None: the default one.
pub fn comparator_collation(c: &Collation) -> Option<&str> {
    stand_in(c)?.1.strip_prefix('@')
}

/// The comparison function a `comparator` stand-in collation names.
pub fn comparator_fn(c: &Collation) -> Option<u32> {
    stand_in(c).map(|x| x.0)
}

/// A `comparator` stand-in for `ORDER BY ... USING op`, naming the operator too and
/// carrying its oid (`op_oid`: what EXPLAIN and postgres_fdw's deparse name it by).
pub fn comparator_for_op(f: u32, op: &str, op_oid: u32) -> Option<Arc<Collation>> {
    let mut c = (*comparator(f)?).clone();
    c.name = format!("{COMPARATOR}{f}:{op}");
    c.oid = op_oid;
    Some(Arc::new(c))
}

/// The ordering operator's oid a `comparator_for_op` stand-in carries.
pub fn comparator_op_oid(c: &Collation) -> Option<u32> {
    comparator_op(c).and(Some(c.oid)).filter(|o| *o != 0)
}

/// The ordering operator a `comparator_for_op` stand-in names.
pub fn comparator_op(c: &Collation) -> Option<&str> {
    stand_in(c)?.1.strip_prefix(':')
}

/// Two values of key column `k` (`partsupfunc` under `partcollation`).
pub fn key_cmp(k: usize, a: &Value, b: &Value) -> Ordering {
    let coll = key_coll(k);
    if let Some(c) = &coll
        && comparator_fn(c).is_some()
        && !a.is_null()
        && !b.is_null()
    {
        return comparator_cmp(c, a, b).unwrap_or_else(|| a.cmp_total(b));
    }
    match (a, b, coll) {
        (Value::Text(x), Value::Text(y), Some(c)) => c.cmp(x, y),
        (a, b, Some(c)) if !a.is_null() && !b.is_null() => crate::types::collation::cmp_values(&c, a, b),
        _ => a.cmp_total(b),
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PartStrategy {
    List,
    Range,
    Hash,
}

impl PartStrategy {
    /// pg_partitioned_table.partstrat
    pub fn code(self) -> char {
        match self {
            PartStrategy::List => 'l',
            PartStrategy::Range => 'r',
            PartStrategy::Hash => 'h',
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PartStrategy::List => "LIST",
            PartStrategy::Range => "RANGE",
            PartStrategy::Hash => "HASH",
        }
    }

    /// The access method the key's operator classes are of.
    pub fn class_method(self) -> u32 {
        if self == PartStrategy::Hash { 405 } else { 403 }
    }

    pub fn lower(self) -> &'static str {
        match self {
            PartStrategy::List => "list",
            PartStrategy::Range => "range",
            PartStrategy::Hash => "hash",
        }
    }
}

fn no_class(class: &u32) -> bool {
    *class == 0
}

/// One column of a partition key.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PartKeyCol {
    /// The column, or None for an expression.
    pub col: Option<usize>,
    /// The expression over the table's columns.
    pub expr: Option<super::Def>,
    /// The key's type.
    pub ty: DataType,
    /// Explicit COLLATE.
    pub collation: Option<String>,
    /// Its operator class by name, when it isn't Postgres's default one for the type: what builds before `class` go by,
    /// kept as the class is called now.
    pub opclass: Option<String>,
    /// That class (0: the type's default, or a table's from before, whose class is the one `opclass` names:
    /// `PartKeyCol::class_in`). (Not stored as 0: a table's record is then what the build before wrote, which a transaction
    /// that one prepared compares with.)
    #[serde(default, skip_serializing_if = "no_class")]
    pub class: u32,
}

impl PartKeyCol {
    /// The operator class of a key column that names one (0: the type's default one). By its name alone builds before
    /// `class` took the oldest made one of the access method, whatever its schema, and so do their tables here.
    pub fn class_in(&self, cat: &super::Catalog, strategy: PartStrategy) -> u32 {
        let (0, Some(name)) = (self.class, &self.opclass) else { return self.class };
        let am = strategy.class_method();
        let made = cat.opclasses.values().filter(|c| c.method == am && &c.name == name).map(|c| c.oid).min();
        made.unwrap_or_else(|| super::system::opclass_oid(am, name).unwrap_or(0))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PartKey {
    pub strategy: PartStrategy,
    pub cols: Vec<PartKeyCol>,
    /// How HASH partitions' rows are routed: 1 (`KEY_HASH`) hashes equal values alike and every
    /// value by what it holds; 0, a table's from before, some types not (`rehashed`): its rows stay
    /// where they are, new ones follow them, and nothing is pruned by it (`PartLevel::old_order`).
    #[serde(default)]
    pub hash: u32,
}

/// `PartKey::hash` of a new table.
pub const KEY_HASH: u32 = 1;

/// Whether a hash partition key of type `ty`, under nondeterministic collation `nondet` or none, was
/// hashed otherwise before `KEY_HASH`: a bpchar with its trailing spaces under such a collation, so
/// equal ones went to different partitions; a range, a composite and an extension's type not at
/// all, so all went to one.
fn rehashed(ty: &DataType, nondet: bool) -> bool {
    match ty {
        DataType::Bpchar(_) => nondet,
        DataType::Array(e) => rehashed(e, nondet),
        DataType::Range(_) | DataType::Multirange(_) | DataType::Row(_) => true,
        DataType::Base(b) => b.ext != 0,
        _ => false,
    }
}

/// The hash of `v`, not NULL, of type `ty` compared under `coll`, as PostgreSQL's hash support
/// functions make it of its parts (hash_range_extended, hash_record_extended, hash_array_extended,
/// hashbpcharextended). None: a type without one.
fn deep_hash(v: &Value, ty: &DataType, coll: Option<&Collation>) -> Option<u64> {
    let rotate = |v: u64| ((v << 1) & 0xffff_fffe_ffff_fffe) | ((v >> 31) & 0x0000_0001_0000_0001);
    let step = |h: u64, x: u64| (h << 5).wrapping_sub(h).wrapping_add(x);
    let range = |r: &crate::types::range::Range, sub: &DataType| -> Option<u64> {
        let flags = match r.empty {
            true => 0x01,
            false => {
                u32::from(r.lower_inc) << 1 | u32::from(r.upper_inc) << 2 | u32::from(r.lower.is_none()) << 3 | u32::from(r.upper.is_none()) << 4
            }
        };
        let bound = |b: &Option<Value>| match b {
            Some(v) if !r.empty => deep_hash(v, sub, coll),
            _ => Some(0),
        };
        let h = crate::types::hash::hash_uint32_extended(flags, PARTITION_SEED) ^ bound(&r.lower)?;
        Some(rotate(h) ^ bound(&r.upper)?)
    };
    match (v, ty) {
        (Value::Text(s), _) if let Some(c) = coll.filter(|c| !c.deterministic && c.labels.is_none()) => {
            let s = if matches!(ty, DataType::Bpchar(_)) { crate::types::text::bpchar_trim(s) } else { s };
            Some(hash_bytes_extended(&c.key(s), PARTITION_SEED))
        }
        (Value::Array(a), DataType::Array(e)) => a.items.iter().try_fold(1, |h, x| {
            Some(step(h, if x.is_null() { 0 } else { deep_hash(x, e, coll)? }))
        }),
        (Value::Range(r), DataType::Range(t)) => range(r, &t.subtype),
        (Value::Multirange(m), DataType::Multirange(t)) => m.iter().try_fold(1, |h, r| Some(step(h, range(r, &t.subtype)?))),
        (Value::Record(fields), DataType::Row(t)) => fields.iter().zip(&t.fields).enumerate().try_fold(0, |h, (i, (x, (_, t)))| {
            let coll = coll.and_then(|c| c.fields.as_ref()).and_then(|f| f.get(i)?.as_deref());
            Some(step(h, if x.is_null() { 0 } else { deep_hash(x, t, coll)? }))
        }),
        (Value::Ext(kind, b), _) => crate::ext::types::hash_extended(*kind, b, PARTITION_SEED),
        _ => value_hash(v, ty, PARTITION_SEED),
    }
}

/// The key columns of HASH partitioned table `t` no value of which can be hashed, each with what
/// hash_record_extended, hash_array_extended or hash_range_extended says of it: a part of the
/// type has no extended hash function. (A table hashed as before `KEY_HASH` takes them still.)
pub fn unhashable(cat: &super::Catalog, t: &super::Table, path: &[String]) -> Vec<(usize, String)> {
    let Some(key) = t.partkey.as_ref().filter(|k| k.strategy == PartStrategy::Hash && k.hash >= KEY_HASH) else {
        return Vec::new();
    };
    let of = |k: &PartKeyCol| k.opclass.is_none().then(|| lacking_part(cat, &k.ty, k.col.and_then(|i| t.columns.get(i)?.domain), path)).flatten();
    key.cols.iter().enumerate().filter_map(|(i, k)| Some((i, of(k)?))).collect()
}

/// `unhashable`'s error for `key`, a row's.
pub fn check_hashable(lacking: &[(usize, String)], key: &[Value]) -> crate::Result<()> {
    match lacking.iter().find(|(i, _)| key.get(*i).is_some_and(|v| !v.is_null())) {
        Some((_, e)) => Err(crate::error::Error::new(crate::error::code::UNDEFINED_FUNCTION, e.clone())),
        None => Ok(()),
    }
}

/// Which part of a value of type `ty`, declared as `domain` (or an array of one), has no extended
/// hash function.
fn lacking_part(cat: &super::Catalog, ty: &DataType, domain: Option<u32>, path: &[String]) -> Option<String> {
    let lacks = |part: &DataType, domain: Option<u32>, what: &str| {
        // (The type cache looks for a range's hash function, and not through a domain.)
        let ranged = matches!(part, DataType::Range(_) | DataType::Multirange(_)) && domain.is_some();
        let hashed = !ranged
            && match part {
                DataType::Row(_) | DataType::Array(_) | DataType::Range(_) | DataType::Multirange(_) => lacking_part(cat, part, domain, path).is_none(),
                DataType::Base(b) if b.ext != 0 => crate::ext::types::has_extended_hash(b.ext),
                _ => has_hash_class(cat, part),
            };
        (!hashed).then(|| format!("could not identify {what} hash function for type {}", cat.format_type(&part.without_typmod(), domain, path)))
    };
    match ty {
        DataType::Row(r) => {
            let domains = cat.row_field_domains(r).unwrap_or_default();
            r.fields.iter().enumerate().find_map(|(i, (_, t))| lacks(t, domains.get(i).copied().flatten(), "an extended"))
        }
        DataType::Array(e) => {
            let of = domain.and_then(|d| match cat.domain_type(d)? {
                (d, true) => Some(d.oid),
                (d, false) => cat.domain_array_base(d).and_then(|a| Some(cat.domain_type(a)?.0.oid)),
            });
            lacks(e, of, "an extended")
        }
        DataType::Range(r) | DataType::Multirange(r) => lacks(&r.subtype, r.subtype_domain, "a"),
        _ => None,
    }
}

/// Hash partitioned table `t`, whose rows were where an older build put them and which holds none now,
/// with the hash of a new one. None: it has that, or its key couldn't be hashed by it.
pub fn with_key_hash(cat: &super::Catalog, t: &super::Table) -> Option<super::Table> {
    let key = t.partkey.as_ref().filter(|k| k.strategy == PartStrategy::Hash)?;
    if !keeps_old_places(cat, t) || key.cols.iter().any(|k| lacks_function_2(&k.ty)) {
        return None;
    }
    let mut new = t.clone();
    new.partkey = Some(PartKey { hash: KEY_HASH, ..key.clone() });
    unhashable(cat, &new, &[]).is_empty().then_some(new)
}

/// Whether type `ty` has a default hash operator class. (int2vector's is array_ops: it is an array.)
pub fn has_hash_class(cat: &super::Catalog, ty: &DataType) -> bool {
    matches!(ty, DataType::Int2Vector) || cat.default_opclass(405, ty) != 0
}

/// Whether the default hash operator class of `ty` has no FUNCTION 2, which hash partitions ask for.
pub fn lacks_function_2(ty: &DataType) -> bool {
    matches!(ty, DataType::Base(b) if b.ext != 0 && !crate::ext::types::has_extended_hash(b.ext))
}

/// Whether a value of type `ty` holds an enum's.
pub fn holds_enum(ty: &DataType) -> bool {
    match ty {
        DataType::Enum(..) => true,
        DataType::Array(e) => holds_enum(e),
        DataType::Range(r) | DataType::Multirange(r) => holds_enum(&r.subtype),
        DataType::Row(r) => r.fields.iter().any(|(_, t)| holds_enum(t)),
        _ => false,
    }
}

impl PartKey {
    pub fn types(&self) -> Vec<DataType> {
        self.cols.iter().map(|c| c.ty.clone()).collect()
    }
}

/// A bound value, stored in the row encoding.
#[derive(Clone, Debug)]
pub struct Datum(pub Value);

impl Serialize for Datum {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut out = Vec::new();
        crate::storage::row::encode_value(&mut out, &self.0);
        let h: String = out.iter().map(|b| format!("{b:02x}")).collect();
        s.serialize_str(&h)
    }
}

impl<'de> Deserialize<'de> for Datum {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let h = String::deserialize(d)?;
        let bytes: Vec<u8> = (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16))
            .collect::<std::result::Result<_, _>>()
            .map_err(serde::de::Error::custom)?;
        let mut pos = 0;
        crate::storage::row::decode_value(&bytes, &mut pos)
            .map(Datum)
            .map_err(serde::de::Error::custom)
    }
}

impl PartialEq for Datum {
    fn eq(&self, other: &Self) -> bool {
        self.0.cmp_total(&other.0) == Ordering::Equal
    }
}

/// A range bound's value: MINVALUE, MAXVALUE or a value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum RangeDatum {
    MinValue,
    MaxValue,
    Value(Datum),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum PartBound {
    Default,
    /// FOR VALUES IN (...), possibly including NULL.
    List(Vec<Datum>),
    /// FOR VALUES FROM (...) TO (...): from inclusive, to exclusive.
    Range {
        from: Vec<RangeDatum>,
        to: Vec<RangeDatum>,
    },
    /// FOR VALUES WITH (MODULUS m, REMAINDER r)
    Hash {
        modulus: u32,
        remainder: u32,
    },
}

impl PartBound {
    /// Run `f` on each value of the bound with its key column's number; whether one said it
    /// changed it.
    pub fn each_value(&mut self, f: &mut dyn FnMut(usize, &mut Value) -> bool) -> bool {
        let mut changed = false;
        match self {
            PartBound::Default | PartBound::Hash { .. } => {}
            PartBound::List(v) => v.iter_mut().for_each(|d| changed |= f(0, &mut d.0)),
            PartBound::Range { from, to } => {
                for (i, d) in from.iter_mut().enumerate().chain(to.iter_mut().enumerate()) {
                    if let RangeDatum::Value(d) = d {
                        changed |= f(i, &mut d.0);
                    }
                }
            }
        }
        changed
    }

    pub fn is_default(&self) -> bool {
        matches!(self, PartBound::Default)
    }
}

/// Compare range bounds lexicographically (MINVALUE below every value, MAXVALUE above).
pub fn range_cmp(a: &[RangeDatum], b: &[RangeDatum]) -> Ordering {
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let o = match (x, y) {
            (RangeDatum::MinValue, RangeDatum::MinValue)
            | (RangeDatum::MaxValue, RangeDatum::MaxValue) => return Ordering::Equal,
            (RangeDatum::MinValue, _) | (_, RangeDatum::MaxValue) => Ordering::Less,
            (_, RangeDatum::MinValue) | (RangeDatum::MaxValue, _) => Ordering::Greater,
            (RangeDatum::Value(x), RangeDatum::Value(y)) => key_cmp(i, &x.0, &y.0),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

/// A key tuple against a range bound: Less when the key sorts below it.
pub fn key_vs_bound(key: &[Value], b: &[RangeDatum]) -> Ordering {
    for (i, (k, d)) in key.iter().zip(b).enumerate() {
        let o = match d {
            RangeDatum::MinValue => Ordering::Greater,
            RangeDatum::MaxValue => Ordering::Less,
            RangeDatum::Value(d) => key_cmp(i, k, &d.0),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

/// The row hash of a key (compute_partition_hash_value); NULL keys don't contribute.
pub fn row_hash(key: &[Value], types: &[DataType]) -> u64 {
    let mut h = 0u64;
    for (i, (v, ty)) in key.iter().zip(types).enumerate() {
        if v.is_null() {
            continue;
        }
        // The hash itself, from a made operator class's support function.
        if *ty == DataType::Void {
            if let Some(x) = v.as_i64() {
                h = combine64(h, x as u64);
            }
            continue;
        }
        let coll = key_coll(i);
        if !coll.as_ref().is_some_and(|c| c.legacy_hash) && rehashed(ty, coll.as_ref().is_some_and(|c| !c.deterministic)) {
            if let Some(x) = deep_hash(v, ty, coll.as_deref()) {
                h = combine64(h, x);
            }
            continue;
        }
        // A nondeterministic collation hashes the sort key (hashtextextended).
        if let Value::Text(s) = v
            && let Some(c) = key_coll(i).filter(|c| !c.deterministic)
        {
            h = combine64(h, hash_bytes_extended(&c.key(s), PARTITION_SEED));
            continue;
        }
        // An array of them (hash_array_extended over the elements' hashes, under it).
        if let Value::Array(a) = v
            && matches!(a.elem, DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_))
            && let Some(c) = key_coll(i).filter(|c| !c.deterministic)
        {
            let mut result: u64 = 1;
            for e in &a.items {
                let eh = match e {
                    Value::Text(s) => hash_bytes_extended(&c.key(s), PARTITION_SEED),
                    _ => 0,
                };
                result = (result << 5).wrapping_sub(result).wrapping_add(eh);
            }
            h = combine64(h, result);
            continue;
        }
        if let Some(x) = value_hash(v, ty, PARTITION_SEED) {
            h = combine64(h, x);
        }
    }
    h
}

/// Whether a non-default bound holds a key.
pub fn accepts(bound: &PartBound, key: &[Value], types: &[DataType]) -> bool {
    match bound {
        PartBound::Default => false,
        PartBound::List(vals) => vals.iter().any(|d| {
            if key[0].is_null() {
                d.0.is_null()
            } else {
                !d.0.is_null() && key_cmp(0, &d.0, &key[0]) == Ordering::Equal
            }
        }),
        PartBound::Range { from, to } => {
            !key.iter().any(Value::is_null)
                && key_vs_bound(key, from) != Ordering::Less
                && key_vs_bound(key, to) == Ordering::Less
        }
        PartBound::Hash { modulus, remainder } => {
            row_hash(key, types) % *modulus as u64 == *remainder as u64
        }
    }
}

/// Which of `bounds` holds a key: the matching one, else the default.
pub fn route<'a>(
    bounds: impl Iterator<Item = &'a PartBound> + Clone,
    key: &[Value],
    types: &[DataType],
) -> Option<usize> {
    bounds
        .clone()
        .position(|b| accepts(b, key, types))
        .or_else(|| bounds.into_iter().position(PartBound::is_default))
}

/// Whether a partition with `bound` holds a key, given its siblings (for a default partition).
pub fn fits(bound: &PartBound, siblings: &[PartBound], key: &[Value], types: &[DataType]) -> bool {
    match bound {
        PartBound::Default => !siblings.iter().any(|b| accepts(b, key, types)),
        b => accepts(b, key, types),
    }
}

/// Sort key for the canonical partition order (Postgres's partition bound order): list
/// partitions by their lowest value (NULL-only ones after), range by lower bound, hash by
/// (modulus, remainder), the default last.
pub fn bound_order(a: &PartBound, b: &PartBound) -> Ordering {
    use PartBound as B;
    match (a, b) {
        (B::Default, B::Default) => Ordering::Equal,
        (B::Default, _) => Ordering::Greater,
        (_, B::Default) => Ordering::Less,
        (B::List(x), B::List(y)) => {
            let low = |v: &[Datum]| {
                v.iter()
                    .filter(|d| !d.0.is_null())
                    .min_by(|p, q| key_cmp(0, &p.0, &q.0))
                    .map(|d| d.0.clone())
            };
            match (low(x), low(y)) {
                (Some(p), Some(q)) => key_cmp(0, &p, &q),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        (B::Range { from: x, .. }, B::Range { from: y, .. }) => range_cmp(x, y),
        (
            B::Hash {
                modulus: m1,
                remainder: r1,
            },
            B::Hash {
                modulus: m2,
                remainder: r2,
            },
        ) => (m1, r1).cmp(&(m2, r2)),
        _ => Ordering::Equal,
    }
}

/// A bound value as Postgres's get_const_expr shows it without a type (showtype -1).
pub fn const_text(v: &Value, ty: &DataType, fmt: &crate::types::text::FormatCtx) -> String {
    if v.is_null() {
        return "NULL".into();
    }
    let s = crate::types::text::format_value(v, ty, fmt);
    // Only a non-negative integer, and a numeric that looks like a float constant, go
    // without quotes (int2, int8 and floats are quoted).
    match (v, ty) {
        (Value::Bool(b), _) => (if *b { "true" } else { "false" }).into(),
        (Value::Int4(_), DataType::Int4) if !s.starts_with('-') => s,
        (Value::Numeric(_), DataType::Numeric(_))
            if s.starts_with(|c: char| c.is_ascii_digit()) && s.contains(['e', 'E', '.']) =>
        {
            s
        }
        _ => format!("'{}'", s.replace('\'', "''")),
    }
}

/// pg_get_expr(relpartbound): `FOR VALUES IN ('eu', 'uk')`, `DEFAULT`, …
pub fn bound_text(
    bound: &PartBound,
    types: &[DataType],
    fmt: &crate::types::text::FormatCtx,
) -> String {
    let ty = |i: usize| types.get(i).cloned().unwrap_or(DataType::Text);
    match bound {
        PartBound::Default => "DEFAULT".into(),
        PartBound::List(vals) => format!(
            "FOR VALUES IN ({})",
            vals.iter()
                .map(|d| const_text(&d.0, &ty(0), fmt))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        PartBound::Range { from, to } => {
            let side = |ds: &[RangeDatum]| {
                ds.iter()
                    .enumerate()
                    .map(|(i, d)| match d {
                        RangeDatum::MinValue => "MINVALUE".to_string(),
                        RangeDatum::MaxValue => "MAXVALUE".to_string(),
                        RangeDatum::Value(d) => const_text(&d.0, &ty(i), fmt),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!("FOR VALUES FROM ({}) TO ({})", side(from), side(to))
        }
        PartBound::Hash { modulus, remainder } => {
            format!("FOR VALUES WITH (modulus {modulus}, remainder {remainder})")
        }
    }
}

/// A bound value as typed SQL (`'x'::text`), for partition constraint expressions.
fn typed_literal(cat: &super::Catalog, v: &Value, ty: &DataType) -> String {
    if v.is_null() {
        return format!("NULL::{}", cat.format_type(ty, None, &[]));
    }
    let s = crate::types::text::format_value(v, ty, &crate::types::text::FormatCtx::default());
    format!("'{}'::{}", s.replace('\'', "''"), cat.format_type(ty, None, &[]))
}

/// Bound values as one typed array constant (`'{1,2}'::integer[]`), as array_out writes
/// its elements.
fn array_literal(cat: &super::Catalog, vals: &[&Value], ty: &DataType) -> String {
    let fmt = crate::types::text::FormatCtx::default();
    let items: Vec<String> = vals
        .iter()
        .map(|v| {
            if v.is_null() {
                return "NULL".to_string();
            }
            let s = crate::types::text::format_value(v, ty, &fmt);
            let quote = s.is_empty()
                || s.eq_ignore_ascii_case("null")
                || s.chars().any(|c| matches!(c, '{' | '}' | ',' | '"' | '\\') || c.is_ascii_whitespace());
            if quote {
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                s
            }
        })
        .collect();
    let text = format!("{{{}}}", items.join(","));
    format!("'{}'::{}[]", text.replace('\'', "''"), cat.format_type(ty, None, &[]))
}

/// The key of a partitioned table as SQL over its rows.
fn key_sql(t: &super::Table, key: &PartKey, leaf: Option<(&str, &str)>) -> Vec<String> {
    let me = super::quote_ident(&t.name);
    key.cols
        .iter()
        .map(|k| match (k.col, &k.expr) {
            (Some(i), _) => super::quote_ident(&t.columns[i].name),
            // A whole-row key over the partition: its row as the parent's
            // (ConvertRowtypeExpr).
            (_, Some(e)) if leaf.is_some() && (e.sql == me || e.sql == format!("{me}.*")) => {
                let (schema, name) = leaf.unwrap();
                format!(
                    "({}.*)::{}.{me}",
                    super::quote_ident(name),
                    super::quote_ident(schema)
                )
            }
            (_, Some(e)) => format!("({})", e.sql),
            _ => String::new(),
        })
        .collect()
}

/// `k IS [NOT] NULL` of a partition key, as get_qual_for_list's NullTest (argisrow false)
/// reads: on a composite key, whether the value itself is null.
fn key_null_test(k: &str, ty: &crate::types::DataType, not: bool) -> String {
    match (ty, not) {
        (crate::types::DataType::Row(_) | crate::types::DataType::Record, true) => {
            format!("({k} IS DISTINCT FROM NULL)")
        }
        (crate::types::DataType::Row(_) | crate::types::DataType::Record, false) => {
            format!("({k} IS NOT DISTINCT FROM NULL)")
        }
        (_, true) => format!("({k} IS NOT NULL)"),
        (_, false) => format!("({k} IS NULL)"),
    }
}

/// The operators `<`, `<=`, `=`, `>=` and `>` of a key column's operator class; 0: the type's.
fn operators_of(cat: &super::Catalog, strategy: PartStrategy, k: &PartKeyCol) -> [u32; 5] {
    let class = match strategy {
        PartStrategy::Hash => None,
        _ => cat.opclass_info(k.class_in(cat, strategy)),
    };
    std::array::from_fn(|i| class.as_ref().map_or(0, |c| cat.opfamily_member(c.family, c.intype, c.intype, i as i16 + 1)))
}

/// The users' operators in partition `oid`'s constraint (`constraint_sql`) that its keys' operator classes bring, and their functions.
pub fn constraint_operators(cat: &super::Catalog, oid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = oid;
    while let Some(parent) = cat.tables.get(&cur).filter(|t| t.partbound.is_some()).and_then(|t| cat.tables.get(t.inherits.first()?)) {
        for (key, k) in parent.partkey.iter().flat_map(|key| key.cols.iter().map(move |k| (key, k))) {
            out.extend(operators_of(cat, key.strategy, k).iter().filter_map(|o| cat.operators.get(o)).flat_map(|o| [o.oid, o.func]));
        }
        cur = parent.oid;
    }
    out
}

/// `operators_of` each key column, as SQL (get_partition_operator).
fn key_operators(cat: &super::Catalog, key: &PartKey) -> Vec<[String; 5]> {
    const TYPE: [&str; 5] = ["<", "<=", "=", ">=", ">"];
    let of = |k: &PartKeyCol| {
        let ops = operators_of(cat, key.strategy, k);
        std::array::from_fn(|i| {
            let op = ops[i];
            match (crate::sql::func::operator_by_oid(op), cat.operators.get(&op)) {
                (Some(o), _) => o.name.to_string(),
                (_, Some(o)) => format!("OPERATOR({}.{})", super::quote_ident(cat.schema_name(o.schema)), o.name),
                _ => TYPE[i].to_string(),
            }
        })
    };
    key.cols.iter().map(of).collect()
}

/// One level's partition constraint as a list of ANDed SQL items (get_qual_from_partbound).
fn level_items(
    cat: &super::Catalog,
    parent: &super::Table,
    key: &PartKey,
    bound: &PartBound,
    siblings: &[PartBound],
    leaf: Option<(&str, &str)>,
    folded: bool,
) -> Vec<String> {
    let ks = key_sql(parent, key, leaf);
    let types = key.types();
    let ops = key_operators(cat, key);
    let list_expr = |vals: &[&Value], with_null: bool| -> Vec<String> {
        let k = &ks[0];
        let eq = &ops[0][2];
        let cmp = match vals {
            [] => None,
            [v] => Some(format!("({k} {eq} {})", typed_literal(cat, v, &types[0]))),
            // An array key can't be compared with = ANY: an OR of equalities.
            vs if types[0].is_array() => Some(format!(
                "({})",
                vs.iter()
                    .map(|v| format!("({k} {eq} {})", typed_literal(cat, v, &types[0])))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            )),
            // (Folded by eval_const_expressions: an array constant.)
            vs if folded => Some(format!("({k} {eq} ANY ({}))", array_literal(cat, vs, &types[0]))),
            vs => Some(format!(
                "({k} {eq} ANY (ARRAY[{}]))",
                vs.iter()
                    .map(|v| typed_literal(cat, v, &types[0]))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
        match (with_null, cmp) {
            (true, Some(c)) => vec![format!("({} OR {c})", key_null_test(k, &types[0], false))],
            (true, None) => vec![key_null_test(k, &types[0], false)],
            (false, Some(c)) => vec![key_null_test(k, &types[0], true), c],
            (false, None) => Vec::new(),
        }
    };
    let range_arms = |from: &[RangeDatum], to: &[RangeDatum]| -> Vec<String> {
        let n = ks.len();
        let mut out = Vec::new();
        let mut i = 0;
        while i < n {
            match (&from[i], &to[i]) {
                (RangeDatum::Value(a), RangeDatum::Value(b)) if a == b => {
                    out.push(format!("({} {} {})", ks[i], ops[i][2], typed_literal(cat, &a.0, &types[i])));
                    i += 1;
                }
                _ => break,
            }
        }
        let side = |ds: &[RangeDatum], lower: bool| -> Option<String> {
            let mut arms = Vec::new();
            for j in i..n {
                let RangeDatum::Value(v) = &ds[j] else { break };
                let last = j + 1 == n || !matches!(ds[j + 1], RangeDatum::Value(_));
                let op = match (lower, last) {
                    (true, true) if j + 1 == n || ds[j + 1] == RangeDatum::MinValue => &ops[j][3],
                    (true, _) => &ops[j][4],
                    (false, true) if j + 1 < n && ds[j + 1] == RangeDatum::MaxValue => &ops[j][1],
                    (false, _) => &ops[j][0],
                };
                let mut parts: Vec<String> = (i..j)
                    .map(|k| match &ds[k] {
                        RangeDatum::Value(w) => {
                            format!("({} {} {})", ks[k], ops[k][2], typed_literal(cat, &w.0, &types[k]))
                        }
                        _ => String::new(),
                    })
                    .collect();
                parts.push(format!(
                    "({} {op} {})",
                    ks[j],
                    typed_literal(cat, &v.0, &types[j])
                ));
                arms.push(if parts.len() == 1 {
                    parts.pop().unwrap()
                } else {
                    format!("({})", parts.join(" AND "))
                });
            }
            match arms.len() {
                0 => None,
                1 => arms.pop(),
                _ => Some(format!("({})", arms.join(" OR "))),
            }
        };
        if i < n {
            out.extend(side(from, true));
            out.extend(side(to, false));
        }
        out
    };
    match (key.strategy, bound) {
        (PartStrategy::Hash, PartBound::Hash { modulus, remainder }) => {
            vec![format!(
                "satisfies_hash_partition('{}'::oid, {modulus}, {remainder}, {})",
                parent.oid,
                ks.join(", ")
            )]
        }
        (PartStrategy::List, PartBound::List(vals)) => {
            let nonnull: Vec<&Value> = vals.iter().map(|d| &d.0).filter(|v| !v.is_null()).collect();
            list_expr(&nonnull, vals.iter().any(|d| d.0.is_null()))
        }
        (PartStrategy::List, PartBound::Default) => {
            let mut all: Vec<&Value> = siblings
                .iter()
                .flat_map(|b| match b {
                    PartBound::List(v) => v.iter().map(|d| &d.0).collect::<Vec<_>>(),
                    _ => Vec::new(),
                })
                .filter(|v| !v.is_null())
                .collect();
            all.sort_by(|a, b| a.cmp_total(b));
            let null = siblings
                .iter()
                .any(|b| matches!(b, PartBound::List(v) if v.iter().any(|d| d.0.is_null())));
            let items = list_expr(&all, null);
            if items.is_empty() {
                Vec::new()
            } else {
                vec![format!("(NOT ({}))", items.join(" AND "))]
            }
        }
        (PartStrategy::Range, PartBound::Range { from, to }) => {
            let mut items: Vec<String> = (ks.iter().zip(&types))
                .map(|(k, t)| key_null_test(k, t, true))
                .collect();
            items.extend(range_arms(from, to));
            items
        }
        (PartStrategy::Range, PartBound::Default) => {
            let mut sibs: Vec<(&[RangeDatum], &[RangeDatum])> = siblings
                .iter()
                .filter_map(|b| match b {
                    PartBound::Range { from, to } => Some((from.as_slice(), to.as_slice())),
                    _ => None,
                })
                .collect();
            if sibs.is_empty() {
                return Vec::new();
            }
            sibs.sort_by(|a, b| range_cmp(a.0, b.0));
            let arms: Vec<String> = sibs
                .iter()
                .map(|(f, t)| {
                    let a = range_arms(f, t);
                    if a.len() == 1 {
                        a[0].clone()
                    } else {
                        format!("({})", a.join(" AND "))
                    }
                })
                .collect();
            let ors = if arms.len() == 1 {
                arms[0].clone()
            } else {
                format!("({})", arms.join(" OR "))
            };
            let nn: Vec<String> = (ks.iter().zip(&types))
                .map(|(k, t)| key_null_test(k, t, true))
                .collect();
            vec![format!("(NOT ({} AND {ors}))", nn.join(" AND "))]
        }
        _ => Vec::new(),
    }
}

/// A partition's whole partition constraint (its own level and every ancestor's) as SQL
/// over its rows, or None when it has none (pg_get_partition_constraintdef).
pub fn constraint_sql(cat: &super::Catalog, oid: u32) -> Option<String> {
    constraint_sql_with(cat, oid, false)
}

/// `constraint_sql` as eval_const_expressions leaves it (a list bound's values one array
/// constant): DETACH CONCURRENTLY's CHECK constraint (DetachAddConstraintIfNeeded).
pub fn constraint_sql_folded(cat: &super::Catalog, oid: u32) -> Option<String> {
    constraint_sql_with(cat, oid, true)
}

fn constraint_sql_with(cat: &super::Catalog, oid: u32, folded: bool) -> Option<String> {
    let mut levels = Vec::new();
    let leaf = cat
        .tables
        .get(&oid)
        .map(|t| (cat.schema_name(t.schema).to_string(), t.name.clone()));
    let leaf = leaf.as_ref().map(|(s, n)| (s.as_str(), n.as_str()));
    let mut cur = oid;
    while let Some(t) = cat.tables.get(&cur)
        && let Some(bound) = &t.partbound
        && let Some(parent) = t.inherits.first().and_then(|p| cat.tables.get(p))
        && let Some(key) = &parent.partkey
    {
        let siblings: Vec<PartBound> = cat
            .children(parent.oid)
            .iter()
            .filter(|c| **c != cur)
            .filter_map(|c| cat.tables.get(c).and_then(|s| s.partbound.clone()))
            .collect();
        levels.push(level_items(cat, parent, key, bound, &siblings, leaf, folded));
        cur = parent.oid;
    }
    let items: Vec<String> = levels.into_iter().rev().flatten().collect();
    if items.is_empty() {
        return None;
    }
    Some(items.join(" AND "))
}

/// What the names of the keys in partition `oid`'s constraint (`constraint_sql`) mean; an error when that
/// can't be told of one.
pub fn constraint_uses(cat: &super::Catalog, oid: u32) -> crate::Result<crate::sql::binder::decisions::Decisions> {
    let mut uses = crate::sql::binder::decisions::Decisions::recording();
    let mut cur = oid;
    while let Some(parent) = cat.tables.get(&cur).filter(|t| t.partbound.is_some()).and_then(|t| cat.tables.get(t.inherits.first()?)) {
        for d in parent.partkey.iter().flat_map(|k| &k.cols).filter_map(|k| k.expr.as_ref()) {
            d.uses.usable()?;
            uses.keep(&d.uses);
        }
        cur = parent.oid;
    }
    Ok(uses)
}
