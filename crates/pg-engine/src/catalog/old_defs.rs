//! Definitions stored by older builds, given what their names mean.
//!
//! Until names format 2 a definition was its text alone (`Def::has_table`), bound again whenever it was
//! used: a built-in's name was the built-in one, most users' objects were named with their schemas, but
//! which overload, operator or cast was meant was chosen each time, among whatever there was by then.
//! Opening a database of before binds each once and keeps the choices.
//!
//! It is bound as the build before did, the last time it was used: with every object it could find, whoever
//! made it. What was made after the definition (its oid is higher; CREATE OR REPLACE keeps one's, so that can't
//! be ruled out) is considered only when the definition doesn't bind without it. Another role's function or
//! operator is reported, and refused where it would be used instead of one that the owner or a superuser made
//! for just these types: it would become part of somebody's definition for good. A name without a schema that
//! isn't a built-in's (some were stored so) is looked for in every schema, among the owner's and superusers'
//! objects, and must be in one only. What isn't decided so is not
//! guessed: the definition is kept, and says what is wrong with it when it is used (`Decisions::broken`).
//! What was decided among several possibilities is reported.
//!
//! A literal of a date or time type was read under each session's settings. It is given the value it has
//! under its owner's (ALTER ROLE's, ALTER DATABASE's or the server's), and reported when another setting
//! gives it another value.

use super::report::Class;
use super::{Catalog, ConstraintKind, Def, Doubt, Function, IndexKey, Table, ViewDef};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::binder::decisions::{Ask, Decisions, Mode};
use crate::sql::binder::place::{Place, exclusion_text};
use crate::sql::binder::{Binder, ast};
use crate::sql::ruleutils as print;
use crate::types::text::{FormatCtx, format_value, parse_value};
use crate::types::{Category, DataType};
use pg_query::NodeEnum;
use pg_query::protobuf::Node;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// `Catalog::names_format` this build writes.
pub const NAMES_FORMAT: u32 = 2;

/// The code of what `Upgrade::decisive` says.
const UNDECIDED: &str = crate::error::code::AMBIGUOUS_FUNCTION;

fn undecided(why: String) -> crate::error::Error {
    crate::error::Error::new(UNDECIDED, why)
}

/// What a definition is, to bind it.
#[derive(Clone, Copy)]
enum Shape<'t> {
    At(Place<'t>),
    View(&'t ViewDef),
    /// Of a rule on this relation: the event, INSTEAD, whether it is the condition.
    Rule(&'t Arc<Table>, char, bool, bool),
    /// A SQL-standard body.
    Body(&'t Function),
}

impl Shape<'_> {
    /// Whether it has to be immutable.
    fn is_frozen(self) -> bool {
        matches!(self, Shape::At(Place::Key(_) | Place::Predicate(_) | Place::Generated(..) | Place::Virtual(..) | Place::Exclude(_)))
    }

    /// Whether something is stored by what it says: an index's entries, a column's values, the partition a row is in, that a CHECK
    /// holds.
    fn stores(self) -> bool {
        self.is_frozen() || matches!(self, Shape::At(Place::Check(_) | Place::Domain(..)))
    }

    /// Its statement or expression as older builds read it (`binder::pin`), or as this one does.
    fn parse(self, sql: &str, old: bool) -> Result<Node> {
        match (self, old && !TYPED.get()) {
            (Shape::At(_) | Shape::Rule(.., true), true) => ast::parse_expr(sql),
            (Shape::At(_) | Shape::Rule(.., true), false) => ast::parse_written_expr(sql),
            (Shape::Body(_), _) => Ok(Node::default()),
            (_, true) => ast::parse_stmt(sql),
            (_, false) => ast::parse_written_stmt(sql),
        }
    }

    fn body(self, sql: &str, old: bool) -> Option<Function> {
        let Shape::Body(f) = self else { return None };
        let uses = if old { Default::default() } else { Arc::new(Decisions::recording()) };
        Some(Function { body: sql.into(), uses, ..f.clone() })
    }

    /// Its statements, or its expression, as older builds read them.
    fn trees(self, sql: &str) -> Option<Vec<Node>> {
        Some(match self {
            Shape::Body(_) => crate::sql::parse::parse(sql).ok()?.into_iter().filter_map(|s| s.stmt).map(|n| *n).collect(),
            _ => vec![self.parse(sql, true).ok()?],
        })
    }

    /// Bind it once, for what is wrong with it.
    fn try_bind(self, b: &mut Binder, sql: &str) -> Result<()> {
        self.bind(b, &self.parse(sql, true)?, sql, true)
    }

    fn bind(self, b: &mut Binder, n: &Node, sql: &str, old: bool) -> Result<()> {
        match self {
            Shape::At(p) => b.bind_at(p, n).map(|_| ()),
            Shape::View(_) => b.analyze_statement(n).map(|_| ()),
            Shape::Rule(t, event, instead, true) => b.check_rule(t, event, Some(n), &[], instead).map(|_| ()),
            Shape::Rule(t, event, instead, false) => b.check_rule(t, event, None, std::slice::from_ref(n), instead).map(|_| ()),
            Shape::Body(_) => print::bind_body(b, &self.body(sql, old).expect("a body")),
        }
    }

    /// Bind it in every way it is used.
    fn every_way(self, ctx: &ExecCtx, cat: &Arc<Catalog>, sql: &str, old: bool, mode: Mode) -> Result<Mode> {
        let n = self.parse(sql, old)?;
        match self {
            Shape::At(p) => print::bind_expr_every_way(ctx, cat, p, &n, mode),
            Shape::View(v) => {
                let names: Vec<String> = v.columns.iter().map(|c| c.0.clone()).collect();
                print::bind_every_way(ctx, cat, &n, &names, mode)
            }
            Shape::Rule(t, event, instead, qual) => {
                let (q, a) = if qual { (Some(&n), None) } else { (None, Some(&n)) };
                print::rule_every_way(ctx, cat, t, (event, instead), q, a, mode)
            }
            Shape::Body(_) => print::body_every_way(ctx, cat, &self.body(sql, old).expect("a body"), mode),
        }
    }
}

thread_local! {
    /// The text being read is as its statement had it, its bare names found by a path (`Upgrade::as_typed`).
    static TYPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static READING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The aggregates a bare name may mean in the definition being read (`Upgrade::aggregates`).
    static AGGREGATES: std::cell::RefCell<Rc<HashSet<u32>>> = Default::default();
}

/// Whether older builds' definitions are being read, by their names: nowhere but in `upgrade`.
pub(crate) fn reading() -> bool {
    READING.get()
}

/// Whether an aggregate is one that a bare name of the definition being read found.
pub(crate) fn on_the_path(oid: u32) -> bool {
    AGGREGATES.with_borrow(|a| a.contains(&oid))
}

struct Reads;

impl Drop for Reads {
    fn drop(&mut self) {
        READING.set(false);
        AGGREGATES.take();
    }
}

/// `sql`, a view's query, with the columns a USING joins on called as it calls them. Builds before a367-64 gave them other
/// names on one side when a column was added to the relation, one with column aliases of its own (`d "..t"(id_1, x) USING
/// (id)`), and the view failed from then on. None: nothing of the kind.
fn mended(sql: &str) -> Option<String> {
    fn relations<'n>(n: &'n mut Node, out: &mut Vec<&'n mut pg_query::protobuf::Alias>) {
        match n.node.as_mut() {
            Some(NodeEnum::RangeVar(rv)) => out.extend(rv.alias.as_mut().filter(|a| ast::alias_name(a).implicit_cols)),
            Some(NodeEnum::JoinExpr(j)) if j.alias.is_none() => {
                for side in [&mut j.larg, &mut j.rarg] {
                    side.as_deref_mut().into_iter().for_each(|x| relations(x, out));
                }
            }
            _ => {}
        }
    }
    let mut n = ast::parse_stmt(sql).ok()?;
    let mut changed = false;
    crate::sql::nodewalk::node(&mut n, &mut |n| {
        let Some(NodeEnum::JoinExpr(j)) = n.node.as_mut() else { return };
        let using = ast::using(j);
        for side in [&mut j.larg, &mut j.rarg] {
            let mut of = Vec::new();
            side.as_deref_mut().into_iter().for_each(|x| relations(x, &mut of));
            for name in &using {
                let columns = |of: &[&mut pg_query::protobuf::Alias]| of.iter().map(|a| ast::names(&a.colnames)).collect::<Vec<_>>();
                if columns(&of).iter().flatten().any(|c| c == name) {
                    continue;
                }
                let theirs = |c: &String| c.strip_prefix(name.as_str()).and_then(|r| r.strip_prefix('_')).is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()));
                let at: Vec<(usize, usize)> = columns(&of).iter().enumerate().flat_map(|(i, l)| l.iter().enumerate().filter(|(_, c)| theirs(c)).map(move |(k, _)| (i, k)).collect::<Vec<_>>()).collect();
                if let [(i, k)] = at[..] {
                    of[i].colnames[k] = ast::mk(NodeEnum::String(pg_query::protobuf::String { sval: name.clone() }));
                    changed = true;
                }
            }
        }
    });
    if changed { ast::deparse_stmt(&n).ok() } else { None }
}

struct Upgrade<'c, 'a> {
    ctx: &'c ExecCtx<'a>,
    cat: Catalog,
    /// Per owner of definitions: the functions and operators, and the casts, not to consider.
    others: HashMap<u32, Rc<(HashSet<u32>, HashSet<u32>)>>,
    /// Per owner: the settings their definitions' literals are read under (`settings_of`).
    settings: HashMap<u32, Rc<FormatCtx>>,
    /// Per owner: `aggregates`.
    aggregates: HashMap<u32, Rc<HashSet<u32>>>,
    /// A definition is read again, with its literals of the clock as expressions (`lived`).
    living: bool,
    /// Whether a literal of the last definitions read could have been another value in some session (`doubtful`).
    doubted: bool,
    /// Tables with one in a virtual generated column: so are their CHECKs.
    virtually: HashSet<u32>,
    /// What the literals that `of_two_meanings` refused a policy for can be, for its report: the literal, its values.
    two: Vec<(String, Vec<String>)>,
    /// `old_collations::compared_otherwise`.
    otherwise: (HashMap<u32, Vec<(String, bool)>>, HashSet<u32>, HashSet<String>),
}

/// Whether `sql` has a NATURAL JOIN.
fn has_natural(shape: Shape, sql: &str) -> bool {
    let natural = |n: &Node| crate::sql::nodewalk::any(n, &mut |n| matches!(&n.node, Some(NodeEnum::JoinExpr(j)) if j.is_natural));
    sql.to_ascii_lowercase().contains("natural") && shape.trees(sql).is_some_and(|t| t.iter().any(natural))
}

/// Whether `sql`, over table `t`, reads one of the columns `of`, or its row as a whole.
fn reads_any(t: &Table, sql: &str, of: &[usize]) -> bool {
    let mut words = Vec::new();
    super::relindex::words_in(sql, &mut words);
    let named = |name: &str| {
        let mut parts = Vec::new();
        super::relindex::words_in(name, &mut parts);
        parts.iter().all(|w| words.contains(w))
    };
    !of.is_empty() && (named(&t.name) || of.iter().any(|i| named(&t.columns[*i].name)))
}

/// What is to be done about a definition that was taken for one of the things it can mean.
const MAKE_AGAIN: &str = "make it again if that isn't meant";

/// The statements that make a policy's condition `sql` again with each literal of `two` written as what it can be: one for each
/// value of a single literal, one to fill in for several. None: they aren't in it as such.
fn written_out(alter: &str, sql: &str, two: &[(String, Vec<String>)]) -> Option<String> {
    let quoted = |s: &str| format!("'{}'", s.replace('\'', "''"));
    if two.is_empty() || two.iter().any(|(text, _)| !sql.contains(&quoted(text))) {
        return None;
    }
    if let [(text, values)] = two {
        let one = |v: &String| format!("{alter} ({})", sql.replace(&quoted(text), &quoted(v)));
        return Some(format!("whichever is meant of: {}", values.iter().map(one).collect::<Vec<_>>().join("; ")));
    }
    Some(format!("{alter} ({sql}), with each of these literals written as the value that is meant"))
}

/// Why a policy whose `dates` are others under other settings is refused.
fn of_two_meanings(dates: &[String]) -> String {
    format!("it depends on the DateStyle or IntervalStyle it was made under, and that isn't known: {}. Make it again with dates as year-month-day and a sign at each part of an interval", dates.join(", "))
}

/// The values of `text`, of a date's, time's or interval's type, under each order of day, month and year, or each style of
/// intervals, that it can be read in, all else as in `under`; and the settings of each. (An order it can't be read in is none it was
/// made under.)
pub(crate) fn readings(text: &str, ty: &DataType, under: &FormatCtx) -> Vec<(crate::types::Value, FormatCtx)> {
    use crate::types::datetime::DateOrder;
    use crate::types::text::IntervalStyle;
    let plain = FormatCtx::default();
    let mut out: Vec<(crate::types::Value, FormatCtx)> = Vec::new();
    for (order, style) in [(DateOrder::Mdy, IntervalStyle::Postgres), (DateOrder::Dmy, IntervalStyle::SqlStandard), (DateOrder::Ymd, IntervalStyle::Postgres)] {
        let mut f = FormatCtx { literals: None, ..under.clone() };
        match ty.category() {
            Category::Timespan => f.interval_style = style,
            _ => f.date_style.order = order,
        }
        if let Ok(v) = parse_value(text, ty, &f)
            && !out.iter().any(|o| format_value(&o.0, ty, &plain) == format_value(&v, ty, &plain))
        {
            out.push((v, f));
        }
    }
    out
}

/// The foreign keys of partitioned tables that some of their partitions lack: the table, the key, those partitions. Until this
/// build ALTER TABLE .. ADD COLUMN .. REFERENCES gave the key to the partitioned table alone, and its partitions' rows went
/// unchecked. Nothing gives it to them at the upgrade (their rows may break it): `tools/partition-foreign-keys.sql` says how.
pub fn keys_partitions_lack(cat: &Catalog) -> Vec<(String, String, String)> {
    let name = |t: &Table| format!("{}.{}", super::quote_ident(cat.schema_name(t.schema)), super::quote_ident(&t.name));
    let mut out = Vec::new();
    for t in cat.tables.values().filter(|t| t.partkey.is_some()) {
        // (Not the entries a key has for each partition of the table it refers to: those are this table's alone.)
        let entry = |c: &super::Constraint| c.parent != 0 && t.constraints.iter().any(|k| k.oid == c.parent);
        for key in t.constraints.iter().filter(|c| matches!(c.kind, ConstraintKind::ForeignKey { .. }) && !entry(c)) {
            let parts = cat.partitions(t.oid).into_iter().filter_map(|p| cat.tables.get(&p));
            let without: Vec<String> = parts.filter(|p| !p.detach_pending && !p.constraints.iter().any(|c| c.parent == key.oid)).map(|p| name(p)).collect();
            if !without.is_empty() {
                out.push((name(t), super::quote_ident(&key.name), without.join(", ")));
            }
        }
    }
    out
}

/// What happens until a table is mended whose rows no dump brings back.
pub const NONE_OF_ITS_ROWS: &str = "whatever uses it fails, and a restored dump has none of the table's rows. pg_dump stops at the table and says so, with --inserts too; another client that reads the rows for a dump isn't stopped";

/// The same where the table goes on as before (`by_a_setting`).
pub const NONE_OF_ITS_ROWS_BY_A_SETTING: &str = "a restored dump has none of the table's rows. pg_dump stops at the table and says so, with --inserts too; another client that reads the rows for a dump isn't stopped";

/// The error of dumping table `t`.
pub fn lost_in_a_dump(cat: &Catalog, t: &Table, why: String, mend: &str) -> Error {
    let name = format!("{}.{}", super::quote_ident(cat.schema_name(t.schema)), super::quote_ident(&t.name));
    Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("cannot copy table \"{}\": a restored dump would have none of its rows", t.name))
        .detail(why)
        .hint(format!("{mend} pg_dump --exclude-table-data='{name}' leaves its rows out, COPY (SELECT ...) TO writes them."))
}

/// The function by which partition key column `k` can't be computed or compared: it, or one it calls, can't be told what it means.
fn raises_in_key(cat: &Catalog, k: &super::partition::PartKeyCol) -> Option<String> {
    // (A string has no table of what its names mean: it is read as it runs.)
    let broken = |f: &Function| f.sql_body.is_some() && f.uses.is_broken();
    if !cat.functions.values().any(|f| broken(f)) && !cat.views.values().any(|v| v.query.uses.is_broken()) {
        return None;
    }
    let of = cat.functions.values().filter(|f| broken(f)).map(|f| f.oid).collect();
    let views = cat.views.values().filter(|v| v.query.uses.is_broken()).map(|v| v.name.clone()).collect();
    let raise = calling(cat, of, views, false);
    let class = |n: &String| cat.opclasses.values().filter(|o| n.ends_with(&o.name)).flat_map(|o| cat.opmembers.values().filter(|m| m.family == o.family).map(|m| m.object)).collect::<Vec<_>>();
    let used = k.expr.iter().flat_map(|d| d.uses.users().map(|(_, oid)| oid)).chain(k.opclass.iter().flat_map(class));
    let function = |oid: u32| cat.operators.get(&oid).map_or(oid, |o| o.func);
    let f = used.map(function).find(|oid| raise.contains(oid))?;
    cat.functions.get(&f).map(|f| super::quote_ident(&f.name))
}

/// Why a dump of table `t` would be restored without its rows, whatever stands in it: a stored generated column of its, or the
/// partition key it is under, is a definition that nobody can tell the meaning of. The first is computed again for each row, and
/// without the second there is no table to put them in.
pub fn not_restored(cat: &Catalog, t: &Table) -> Option<Error> {
    let name = |t: &Table| format!("{}.{}", super::quote_ident(cat.schema_name(t.schema)), super::quote_ident(&t.name));
    let err = |what: String, why: Error, mend: String| lost_in_a_dump(cat, t, format!("What {what} means can't be told: {}", why.detail.as_deref().unwrap_or_default()), &mend);
    for c in t.columns.iter().filter(|c| !c.dropped && !c.virtual_gen) {
        if let Some(why) = c.generated.as_ref().and_then(|d| d.uses.trouble()) {
            let alter = format!("ALTER TABLE {} ALTER COLUMN {}", name(t), super::quote_ident(&c.name));
            return Some(err(format!("its generated column \"{}\"", c.name), why, format!("{alter} SET EXPRESSION AS (...) says it anew, {alter} DROP EXPRESSION keeps the values.")));
        }
    }
    let mut at = Some(t);
    while let Some(x) = at {
        let mend = || format!("Make table {} again and move the rows there from each partition.", name(x));
        for k in x.partkey.iter().flat_map(|k| &k.cols) {
            if let Some(why) = k.expr.as_ref().and_then(|d| d.uses.trouble()) {
                return Some(err(format!("the partition key of table \"{}\"", x.name), why, mend()));
            }
            if let Some(f) = raises_in_key(cat, k) {
                return Some(err(format!("function {f}, which the partition key of table \"{}\" needs,", x.name), Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "").detail("it, or something it calls, is stored by an older version"), mend()));
            }
        }
        at = x.partbound.as_ref().and_then(|_| x.inherits.first()).and_then(|p| cat.tables.get(p)).map(|p| &**p);
    }
    None
}

/// The generated column of table `t`, or the partition key it is under, that converts a constant by a setting
/// (`Expr::converts_by_a_setting`), and what mends it: no restore makes such a table, so a dump would lose its rows.
pub fn by_a_setting(cat: &Catalog, t: &Arc<Table>, ctx: &ExecCtx) -> Option<(String, String)> {
    let computed = |x: &Table| x.partkey.iter().any(|k| k.cols.iter().any(|k| k.expr.is_some()));
    if t.partbound.is_none() && !computed(t) && !t.columns.iter().any(|c| c.generated.is_some()) {
        return None;
    }
    let name = |t: &Table| format!("{}.{}", super::quote_ident(cat.schema_name(t.schema)), super::quote_ident(&t.name));
    crate::sql::binder::only_looking(|| {
        let mut b = Binder::new(ctx, Vec::new());
        let mut found = |place: Place, d: &Def| b.bind_def_at(place, d).is_ok_and(|e| e.converts_by_a_setting());
        for (_, c) in t.live_columns() {
            if c.generated.as_ref().is_some_and(|d| found(Place::Generated(t, &c.ty, &c.name), d)) {
                let alter = format!("ALTER TABLE {} ALTER COLUMN {}", name(t), super::quote_ident(&c.name));
                let or = if c.virtual_gen { "drop the column, which holds no values".into() } else { format!("{alter} DROP EXPRESSION, which keeps the values") };
                return Some((format!("generated column \"{}\"", c.name), format!("{alter} SET EXPRESSION AS (...) with the converted value itself, or {or}")));
            }
        }
        let mut at = Some(t.clone());
        while let Some(x) = at {
            if x.partkey.iter().flat_map(|k| &k.cols).any(|k| k.expr.as_ref().is_some_and(|d| found(Place::Key(&x), d))) {
                return Some((format!("the partition key of table \"{}\"", x.name), format!("make table {} again with the converted value itself in its key, and move the rows there", name(&x))));
            }
            at = x.partbound.as_ref().and_then(|_| x.inherits.first()).and_then(|p| cat.tables.get(p)).cloned();
        }
        None
    })
}

/// The definitions of `cat` that would be refused if they were written now: a literal of a composite type in them breaks a CHECK of a
/// field's domain, which the builds before didn't look at. Each with why, and what a restored dump is without. Asked once the upgrade has
/// ended: a CHECK that is NOT VALID, of the user's or since, stands behind the data in a dump, and so behind the tables, views and functions;
/// only what is made after it meets it. (Only a CHECK that calls nothing of a user's is asked: nobody's function runs here, nor where such
/// a literal is written.)
pub fn refused_anew(cat: &Arc<Catalog>, ctx: &ExecCtx) -> Vec<(String, String, &'static str)> {
    const ROWS: &str = "what computes it fails, and a restored dump has neither the table nor its rows";
    const READ: &str = "what reads it fails, and a restored dump has neither it nor that";
    const GONE: &str = "what computes it fails, and a restored dump doesn't have it";
    const USED: &str = "what computes it fails, and a restored dump has neither it nor what uses it, a table with its rows too";
    if cat.no_field_domains() {
        return Vec::new();
    }
    let mut before = (**cat).clone();
    for d in cat.domains.values().filter(|d| !d.invalid.is_empty()) {
        let mut n = (**d).clone();
        n.checks.retain(|c| !d.invalid.contains(&c.0));
        before.domains.insert(n.oid, Arc::new(n));
    }
    let before = Arc::new(before);
    let mut out: Vec<(String, String, &'static str)> = Vec::new();
    let mut ask = |all: bool, shape: Shape, d: &Def, object: &dyn Fn() -> String, without: &'static str| {
        let cat = if all { cat } else { &before };
        let ctx = ctx.child_over(cat.clone());
        let mut b = Binder::new(&ctx, Vec::new());
        b.cat = cat.clone();
        crate::sql::binder::note_catalog(cat);
        // (Not `following`: a domain's CHECK would be stood in for, and refuse nothing.)
        (b.skip_procs, b.nothing_runs, b.unplanned, b.closed_bodies, b.as_written) = (true, true, true, true, true);
        let Ok(n) = shape.parse(&d.sql, false) else { return };
        if let Err(e) = b.with_mode(d.uses.stored(), |b| shape.bind(b, &n, &d.sql, false)).0
            && matches!(e.code, code::CHECK_VIOLATION | code::NOT_NULL_VIOLATION)
        {
            let one = (object(), e.message.to_string(), without);
            if !out.contains(&one) {
                out.push(one);
            }
        }
    };
    let named = |kind: &str, schema: u32, name: &str| Upgrade::named(cat, kind, schema, name);
    let quote = |name: &str| super::quote_ident(name);
    for t in cat.tables.values() {
        let table = || named("table", t.schema, &t.name);
        for (i, c) in t.live_columns() {
            if let Some(d) = c.default.as_ref().or(c.generated.as_ref()) {
                ask(false, Shape::At(Place::column(t, i)), d, &|| format!("column {} of {}", quote(&c.name), table()), ROWS);
            }
        }
        for con in &t.constraints {
            if let ConstraintKind::Check { expr, .. } = &con.kind {
                ask(!con.validated, Shape::At(Place::Check(t)), expr, &|| format!("constraint {} of {}", quote(&con.name), table()), if con.validated { ROWS } else { GONE });
            }
        }
        for d in t.partkey.iter().flat_map(|k| &k.cols).filter_map(|k| k.expr.as_ref()) {
            ask(false, Shape::At(Place::Key(t)), d, &table, ROWS);
        }
    }
    for x in cat.domains.values() {
        let domain = || named("domain", x.schema, &x.name);
        if let Some(d) = &x.default {
            ask(false, Shape::At(Place::Default(&x.base, &x.name)), d, &domain, USED);
        }
        for c in &x.checks {
            let later = x.invalid.contains(&c.0);
            ask(later, Shape::At(Place::Domain(&x.base, x.over())), &c.1, &domain, if later { GONE } else { USED });
        }
    }
    for f in cat.functions.values() {
        for (i, d) in f.defaults.iter().enumerate().filter_map(|(i, d)| Some((i, d.as_ref()?))) {
            ask(false, Shape::At(Place::arg(f, i)), d, &|| named("function", f.schema, &f.name), GONE);
        }
    }
    for v in cat.views.values().filter(|v| v.oid >= super::FIRST_USER_OID) {
        ask(false, Shape::View(v), &v.query, &|| named("view", v.schema, &v.name), READ);
    }
    let relation = |oid: u32| cat.tables.get(&oid).cloned().or_else(|| cat.views.get(&oid).map(|v| v.as_table()));
    for ix in cat.indexes.values() {
        let Some(t) = cat.index_table(ix.table) else { continue };
        let index = || named("index", t.schema, &ix.name);
        for d in ix.columns.iter().filter_map(|c| if let IndexKey::Expr(d) = &c.key { Some(d) } else { None }) {
            ask(true, Shape::At(Place::Key(&t)), d, &index, GONE);
        }
        if let Some(d) = &ix.predicate {
            ask(true, Shape::At(Place::Predicate(&t)), d, &index, GONE);
        }
    }
    for p in cat.policies.values() {
        let Some(t) = cat.tables.get(&p.table) else { continue };
        for d in p.qual.iter().chain(&p.with_check) {
            ask(true, Shape::At(Place::Policy(t)), d, &|| format!("policy {} on {}", quote(&p.name), named("table", t.schema, &t.name)), GONE);
        }
    }
    for x in cat.triggers.values() {
        let (Some(t), Some(d)) = (relation(x.table), &x.when) else { continue };
        let over = cat.when_table(x).unwrap_or_else(|| t.clone());
        ask(true, Shape::At(Place::When(&over)), d, &|| format!("trigger {} on {}", quote(&x.name), named("table", t.schema, &t.name)), GONE);
    }
    for r in cat.rules.values() {
        let Some(t) = relation(r.table) else { continue };
        let rule = || format!("rule {} on {}", quote(&r.name), named("table", t.schema, &t.name));
        if let Some(d) = &r.qual {
            ask(true, Shape::Rule(&t, r.event, r.instead, true), d, &rule, GONE);
        }
        for d in &r.actions {
            ask(true, Shape::Rule(&t, r.event, r.instead, false), d, &rule, GONE);
        }
    }
    out
}

/// Whether `cat` has an index or a partition key that is computed: a rebuild may follow (`Upgrade::doubted`).
pub fn computes(cat: &Catalog) -> bool {
    let index = |ix: &Arc<super::Index>| ix.predicate.is_some() || ix.columns.iter().any(|c| matches!(c.key, IndexKey::Expr(_)));
    cat.indexes.values().any(index) || cat.tables.values().any(|t| t.partkey.iter().any(|k| k.cols.iter().any(|k| k.expr.is_some())))
}

/// The functions whose SQL-standard body or argument defaults have their meaning from the upgrade, and all that call one,
/// read a view or run a statement put together as they run (which may do either).
fn settled(cat: &Catalog, collations: &HashSet<String>) -> HashSet<u32> {
    // (And a string that names one of several collations of a name: the version before took the first, whatever its schema.)
    let names = |f: &Function| {
        let mut words = Vec::new();
        super::relindex::words_in(&f.body, &mut words);
        words.iter().any(|w| w == "collate") && words.iter().any(|w| collations.contains(w))
    };
    // (Or one that is there no more: the version before took the default one for it, and now the body fails.)
    let gone = |f: &Function| {
        super::old_collations::named_in(&f.body).iter().any(|n| n != "default" && crate::types::collation::static_by_name(n).is_none() && !cat.collations.values().any(|d| d.name == *n))
    };
    // (Or any that compares, or whose result is compared, where the collation of a function's result can have changed.)
    let compares = crate::engine::Engine::results_compare_anew(cat);
    let of = cat.functions.values().filter(|f| f.sql_body.is_some() || f.defaults.iter().any(Option::is_some) || !collations.is_empty() && names(f) || gone(f) || compares && brings(cat, f)).map(|f| f.oid).collect();
    calling(cat, of, cat.views.values().filter(|v| v.oid >= super::FIRST_USER_OID).map(|v| v.name.clone()).collect(), true)
}

/// The functions `of` and all that call one of them or read one of `views`; `any`: or that run a statement put together as they run.
fn calling(cat: &Catalog, mut of: HashSet<u32>, views: Vec<String>, any: bool) -> HashSet<u32> {
    loop {
        let mut names: Vec<String> = of.iter().filter_map(|oid| cat.functions.get(oid)).map(|f| f.name.clone()).chain(views.iter().cloned()).collect();
        if any && !names.is_empty() {
            names.push("execute".into());
        }
        // (By an operator or a cast as well, which a string can name in many ways.)
        let by_operator = cat.operators.values().any(|o| of.contains(&o.func)) || cat.casts.values().any(|c| of.contains(&c.func));
        let calls = |f: &Function| match &f.agg {
            Some(a) => [a.transfn, a.finalfn, a.combinefn, a.mtransfn, a.minvtransfn, a.mfinalfn].iter().any(|p| of.contains(p)),
            None => !matches!(f.language.as_str(), "c" | "internal") && (by_operator || crate::session::ddl::stored::mentions(&f.body, &names)),
        };
        let more: Vec<u32> = cat.functions.values().filter(|f| !of.contains(&f.oid) && calls(f)).map(|f| f.oid).collect();
        if more.is_empty() {
            return of;
        }
        of.extend(more);
    }
}

/// The definitions of `cat` with what they mean. What is to be told about some is in its `upgrade_report`.
pub fn upgrade(ctx: &ExecCtx, cat: &Catalog) -> Result<Catalog> {
    READING.set(true);
    let _reads = Reads;
    let mut u = Upgrade { ctx, cat: cat.clone(), others: HashMap::new(), settings: HashMap::new(), aggregates: HashMap::new(), living: false, doubted: false, virtually: HashSet::new(), two: Vec::new(), otherwise: super::old_collations::compared_otherwise(cat) };
    // (Before anything is put in the place of one: its words are taken out of the index then.)
    for v in cat.views.values().filter(|v| v.defaults.iter().any(Option::is_some)) {
        u.cat.views.parts_mut().1.recount_words(v);
    }
    u.cat.recollated = super::old_collations::in_doubt(cat);
    u.cat = super::old_collations::upgrade(u.cat);
    u.domains()?;
    u.functions()?;
    u.tables()?;
    u.indexes()?;
    u.views()?;
    let old = cat.policies.values().filter(|p| p.qual.iter().chain(&p.with_check).any(|d| !d.has_table())).map(|p| p.oid).collect();
    u.policies()?;
    u.rest()?;
    u.policies_below(old);
    u.computed();
    for (table, key, partitions) in keys_partitions_lack(&u.cat) {
        u.cat.tell(
            Class::Unenforced,
            format!("foreign key {key} of table {table}"),
            format!("its partitions {partitions} lack it: an older version didn't give it to them"),
            "rows that break it may be in them, and more can go in",
            "tools/partition-foreign-keys.sql says how",
        );
    }
    u.cat.names_format = NAMES_FORMAT;
    u.cat.index_keys_begun |= u.cat.catalog_format == 6;
    u.cat.catalog_format = super::persist::CATALOG_FORMAT;
    Ok(u.cat)
}

impl Upgrade<'_, '_> {
    /// Which objects a definition of `owner`'s isn't taken to mean: beside an object of its owner's or a
    /// superuser's of the same name and schema, everybody else's; with none of those, all when they are
    /// several roles'.
    fn others(&mut self, owner: u32) -> Rc<(HashSet<u32>, HashSet<u32>)> {
        if let Some(o) = self.others.get(&owner) {
            return o.clone();
        }
        let cat = &self.cat;
        let trusted = |role: u32| role == owner || cat.is_superuser(role);
        let mut named: BTreeMap<(bool, u32, &str), Vec<(u32, u32)>> = BTreeMap::new();
        for f in cat.functions.values() {
            named.entry((false, f.schema, &f.name)).or_default().push((f.oid, f.owner));
        }
        for o in cat.operators.values() {
            named.entry((true, o.schema, &o.name)).or_default().push((o.oid, o.owner));
        }
        let mut hidden = HashSet::new();
        for objects in named.values() {
            let known = objects.iter().any(|o| trusted(o.1));
            let one = objects.iter().all(|o| o.1 == objects[0].1);
            hidden.extend(objects.iter().filter(|o| if known { !trusted(o.1) } else { !one }).map(|o| o.0));
        }
        let owner_of = |ty: u32| cat.type_owner(ty);
        let casts = (cat.casts.values())
            .filter(|c| c.func != 0)
            .filter(|c| {
                let by = cat.functions.get(&c.func).map(|f| f.owner);
                by.is_some_and(|by| !trusted(by) && owner_of(c.source) != Some(by) && owner_of(c.target) != Some(by))
            })
            .map(|c| c.oid)
            .collect();
        let o = Rc::new((hidden, casts));
        self.others.insert(owner, o.clone());
        o
    }

    /// The settings a new session of `owner`'s has here: a literal such as '2026-06-01 00:00' or '03/04/2026' was
    /// read again under each session's, and which its definition was made under isn't known.
    fn settings_of(&mut self, owner: u32) -> Rc<FormatCtx> {
        if let Some(f) = self.settings.get(&owner) {
            return f.clone();
        }
        let f = Rc::new(self.sets(owner, &["timezone", "datestyle", "intervalstyle", "timezone_abbreviations"]).format_ctx(self.ctx.fmt().clock));
        self.settings.insert(owner, f.clone());
        f
    }

    /// The aggregates on `owner`'s own search path here that are the only users' ones of their names, whoever's they are.
    /// (Elsewhere, one may have waited for a definition whose own was renamed: older builds didn't follow that.)
    fn sole(&mut self, owner: u32) -> Vec<u32> {
        let there = self.path_of(owner);
        let mut names: BTreeMap<&str, Vec<(u32, u32)>> = BTreeMap::new();
        for f in self.cat.functions.values().filter(|f| f.agg.is_some()) {
            names.entry(&f.name).or_default().push((f.oid, f.schema));
        }
        names.values().filter_map(|v| if let [(oid, schema)] = v[..] { there.contains(&schema).then_some(oid) } else { None }).collect()
    }

    /// `owner`'s own search path in this database.
    fn own_path(&self, owner: u32) -> Vec<String> {
        let name = self.cat.roles.get(&owner).map_or_else(String::new, |r| r.name.clone());
        self.sets(owner, &["search_path"]).search_path(&name).iter().map(|s| s.to_string()).collect()
    }

    /// The schemas of `owner`'s own search path in this database.
    fn path_of(&mut self, owner: u32) -> HashSet<u32> {
        self.own_path(owner).iter().filter_map(|s| Some(self.cat.schema_unchecked(s)?.oid)).collect()
    }

    /// The aggregates on `owner`'s own search path in this database that are theirs or a superuser's. The builds before
    /// stored a user's function with its schema, but an aggregate by its bare name, and found it by the path of whoever
    /// used the definition (`max` of a citext column was citext's with that on the path, else text's).
    fn aggregates(&mut self, owner: u32) -> Rc<HashSet<u32>> {
        if let Some(a) = self.aggregates.get(&owner) {
            return a.clone();
        }
        let there = self.path_of(owner);
        let trusted = |role: u32| role == owner || self.cat.is_superuser(role);
        let found = self.cat.functions.values().filter(|f| f.agg.is_some() && there.contains(&f.schema) && trusted(f.owner)).map(|f| f.oid);
        let found = Rc::new(found.collect::<HashSet<u32>>());
        self.aggregates.insert(owner, found.clone());
        found
    }

    /// The settings a session of `owner` in this database begins with, of these.
    fn sets(&self, owner: u32, names: &[&str]) -> crate::session::settings::Settings {
        let mut set = self.ctx.sess.settings.borrow().clone();
        let here = self.ctx.sess.db.name.as_str();
        // (process_settings' order, the most specific last.)
        for (role, database) in [(0, None), (0, Some(here)), (owner, None), (owner, Some(here))] {
            let of = self.cat.role_settings.iter().filter(|e| e.role == role && e.database.as_deref() == database);
            for (name, value) in of.flat_map(|e| &e.settings) {
                if names.iter().any(|n| name.eq_ignore_ascii_case(n)) {
                    // (One that is refused has no effect on a session either.)
                    let _ = set.set_default(name, value, true);
                }
            }
        }
        set
    }

    /// The literals of `uses` that say something else at another time ('now', 'tomorrow 08:00'): type, text, what now.
    fn clocked(&self, uses: &Decisions, under: &FormatCtx) -> Vec<(DataType, String, String)> {
        use crate::types::datetime::Clock;
        let plain = FormatCtx::default();
        let mut then = under.clone();
        then.clock = Clock::at(self.ctx.fmt().clock.now() + 40 * 86_400_000_000);
        let mut out = Vec::new();
        for (ty, _, text, value) in uses.values() {
            let Some(ty) = DataType::from_oid(ty).filter(|t| matches!(t.category(), Category::DateTime)) else { continue };
            if parse_value(text, &ty, &then).is_ok_and(|v| format_value(&v, &ty, &plain) != value) {
                out.push((ty, text.to_string(), value.to_string()));
            }
        }
        out
    }

    /// `sql`, which `was` says the meaning of, with its `clocked` literals as expressions of the clock. Which those are the binder
    /// says, not their spelling: `concat('now')` has a word there. None: that can't be told of all of them.
    /// (`path`, `hidden`: how `was` was read.)
    #[allow(clippy::type_complexity)]
    fn lived(&self, by: (u32, &FormatCtx), shape: Shape, sql: &str, (path, hidden): (&[String], (&HashSet<u32>, &HashSet<u32>)), was: &Decisions, clocked: &[(DataType, String, String)]) -> Option<String> {
        use pg_query::protobuf::a_const::Val;
        // A time that no definition has: a literal that is read as one when it says this is read as one.
        const PROBE: &str = "2001-02-03 04:05:06.000789";
        let whole = matches!(shape, Shape::View(_) | Shape::Rule(.., false));
        let mut trees: Vec<Node> = match shape {
            Shape::Body(_) => crate::sql::parse::parse(sql).ok()?.into_iter().filter_map(|s| s.stmt).map(|n| *n).collect(),
            _ => vec![if whole { ast::parse_stmt(sql) } else { ast::parse_expr(sql) }.ok()?],
        };
        let text = |trees: &[Node]| -> Option<String> {
            let one = |n: &Node| if whole || matches!(shape, Shape::Body(_)) { ast::deparse_stmt(n) } else { ast::deparse_expr(n) };
            Some(trees.iter().map(one).collect::<Result<Vec<_>>>().ok()?.join("; "))
        };
        // The string at place `at`, as `with` or just read: its text.
        let visit = |trees: &mut [Node], at: usize, with: Option<&Node>| -> Option<String> {
            let (mut k, mut found) = (0, None);
            for tree in trees {
                crate::sql::nodewalk::node(tree, &mut |n| {
                    if let Some(NodeEnum::AConst(c)) = &n.node
                        && let Some(Val::Sval(s)) = &c.val
                    {
                        if k == at && found.is_none() {
                            found = Some(s.sval.clone());
                            if let Some(w) = with {
                                *n = w.clone();
                            }
                        }
                        k += 1;
                    }
                });
            }
            found
        };
        let read = |trees: &[Node]| self.read(by, shape, &text(trees)?, path, hidden).ok();
        let quoted = |word: &str| crate::sql::func::string::quote_literal_str(word);
        let probe = ast::parse_expr(&quoted(PROBE)).ok()?;
        let mut at = 0;
        while let Some(word) = visit(&mut trees, at, None) {
            at += 1;
            if !clocked.iter().any(|c| c.1 == word) {
                // An array, a range, a composite with one in it ('[now,)'): read as a whole at each use from now on.
                let Some(of) = clocked.iter().find(|c| {
                    word.match_indices(c.1.as_str()).any(|(i, _)| {
                        let said = format!("{}{PROBE}{}", &word[..i], &word[i + c.1.len()..]);
                        let mut probed = trees.clone();
                        ast::parse_expr(&quoted(&said)).is_ok_and(|n| visit(&mut probed, at - 1, Some(&n)).is_some()) && read(&probed).is_some_and(|uses| uses.values().any(|v| v.2 == PROBE))
                    })
                }) else {
                    continue;
                };
                // (Of the type a cast above it gives it, of the column's, or of one made of what is in it.)
                let ways = std::iter::once(format!("{}::text", quoted(&word))).chain(self.made_of(&of.0, shape).into_iter().map(|t| format!("({}::text)::{t}", quoted(&word))));
                trees = ways.filter_map(|w| ast::parse_expr(&w).ok()).find_map(|w| {
                    let mut tried = trees.clone();
                    visit(&mut tried, at - 1, Some(&w));
                    read(&tried).is_some_and(|now| now.means_what(was)).then_some(tried)
                })?;
                continue;
            }
            let mut probed = trees.clone();
            visit(&mut probed, at - 1, Some(&probe));
            let Some(uses) = read(&probed) else { continue };
            let mut as_times = uses.values().filter(|v| v.2 == PROBE).map(|v| v.0).collect::<Vec<_>>();
            as_times.dedup();
            let ty = match as_times[..] {
                [] => continue,
                [one] => DataType::from_oid(one)?,
                _ => return None,
            };
            let to = ty.display();
            let live = match word.trim().to_ascii_lowercase().as_str() {
                "now" => Some("now()"),
                "today" => Some("CURRENT_DATE"),
                "tomorrow" => Some("(CURRENT_DATE + 1)"),
                "yesterday" => Some("(CURRENT_DATE - 1)"),
                _ => None,
            };
            let with = ast::parse_expr(&live.map_or_else(|| format!("({}::text)::{to}", quoted(&word)), |l| format!("({l})::{to}"))).ok()?;
            visit(&mut trees, at - 1, Some(&with));
            // (One that is an expression is no string any more.)
            at -= usize::from(live.is_some());
        }
        // Every one of them is gone, and every name means what it meant.
        let now = read(&trees)?;
        (now.means_what(was) && self.clocked(&now, by.1).is_empty()).then(|| text(&trees)).flatten()
    }

    /// `sql`, which `was` says the meaning of, with each NATURAL JOIN as the columns it joins on, and what that text means. Older builds
    /// kept the word, but in a view: a rename that gave the sides another column in common, or one less, joined other rows.
    #[allow(clippy::type_complexity)]
    fn joined(&self, (owner, under): (u32, &FormatCtx), shape: Shape, sql: &str, (path, (hidden, casts)): (&[String], (&HashSet<u32>, &HashSet<u32>)), was: &Decisions) -> Option<(String, Decisions)> {
        let whole = matches!(shape, Shape::View(_) | Shape::Rule(.., false));
        let mut trees = shape.trees(sql)?;
        let mut cat = self.cat.clone();
        for c in casts {
            cat.casts.remove(c);
        }
        let cat = Arc::new(cat);
        let base = self.ctx.child_with_path(self.ctx.params, super::names::SearchPath::engine(path.to_vec()));
        let ctx = base.child_over(cat.clone()).reading_as(under);
        let on = {
            let _hide = super::seal::hide(hidden.clone());
            let mut b = Binder::new(&ctx, Vec::new());
            b.cat = cat.clone();
            crate::sql::binder::note_catalog(&cat);
            (b.skip_procs, b.nothing_runs, b.unplanned, b.closed_bodies, b.following) = (true, true, true, true, true);
            b.body_here = matches!(shape, Shape::Body(_));
            (b.deparse, b.refs) = (true, Some(Box::new(crate::sql::binder::refs::RefLog { inside: true, ..Default::default() })));
            shape.try_bind(&mut b, sql).ok()?;
            b.refs.take()?.naturals
        };
        let mut told = true;
        for tree in &mut trees {
            crate::sql::nodewalk::node(tree, &mut |n| {
                if let Some(NodeEnum::JoinExpr(j)) = n.node.as_mut()
                    && j.is_natural
                {
                    let place = ast::join_place(j);
                    let mut cols = on.iter().filter(|x| x.0 == place).map(|x| &x.1);
                    match cols.next() {
                        // (Two at one place: statements of a body, each with its own positions.)
                        Some(c) if cols.all(|x| x == c) => crate::session::ddl::stored::join_on(j, c),
                        _ => told = false,
                    }
                }
            });
        }
        if !told {
            return None;
        }
        let one = |n: &Node| if whole || matches!(shape, Shape::Body(_)) { ast::deparse_stmt(n) } else { ast::deparse_expr(n) };
        let sql = trees.iter().map(one).collect::<Result<Vec<_>>>().ok()?.join("; ");
        let uses = self.read((owner, under), shape, &sql, path, (hidden, casts)).ok()?;
        uses.means_what(was).then_some((sql, uses))
    }

    /// The types a literal that holds a value of type `ty` can be of where `shape` stands: its column's, an array, a range.
    fn made_of(&self, ty: &DataType, shape: Shape) -> Vec<String> {
        let name = |t: &DataType| self.cat.format_type(t, None, &[]);
        let place = match shape {
            Shape::At(Place::Default(t, _) | Place::Generated(_, t, _) | Place::Virtual(_, t, ..)) => Some(name(t)),
            _ => None,
        };
        let ranges: &[&str] = match ty {
            DataType::Date => &["pg_catalog.daterange", "pg_catalog.datemultirange"],
            DataType::Timestamp(_) => &["pg_catalog.tsrange", "pg_catalog.tsmultirange"],
            DataType::Timestamptz(_) => &["pg_catalog.tstzrange", "pg_catalog.tstzmultirange"],
            _ => &[],
        };
        place.into_iter().chain([name(&DataType::Array(Box::new(ty.clone())))]).chain(ranges.iter().map(|r| r.to_string())).collect()
    }

    /// The literals of `uses` that say something else under other settings or at another time, and what they
    /// are taken to say.
    fn doubtful(&self, uses: &Decisions, under: &FormatCtx) -> Vec<String> {
        use crate::types::datetime::{Clock, DateOrder, TimeZone};
        use crate::types::text::IntervalStyle;
        let plain = FormatCtx::default();
        let mut others = Vec::new();
        for (zone, order, style, day) in [
            ("Pacific/Kiritimati", DateOrder::Mdy, IntervalStyle::Postgres, 0),
            ("Pacific/Pago_Pago", DateOrder::Dmy, IntervalStyle::SqlStandard, 40),
            ("UTC", DateOrder::Ymd, IntervalStyle::Postgres, 80),
        ] {
            let mut f = under.clone();
            f.tz = TimeZone::parse(zone).unwrap_or_default();
            (f.date_style.order, f.interval_style) = (order, style);
            f.clock = Clock::at(self.ctx.fmt().clock.now() + day * 86_400_000_000);
            others.push(f);
        }
        let mut out: Vec<String> = Vec::new();
        for (ty, typmod, text, value) in uses.values() {
            let Some(ty) = DataType::from_oid(ty).filter(|t| matches!(t.category(), Category::DateTime | Category::Timespan)) else { continue };
            let ty = if let DataType::Interval(_) = ty { DataType::Interval(typmod) } else { ty };
            let same = |f: &FormatCtx| parse_value(text, &ty, f).is_ok_and(|v| format_value(&v, &ty, &plain) == value);
            if !others.iter().all(same) {
                out.push(format!("'{text}' as {value}"));
            }
        }
        out
    }

    /// The collations `uses` names that were another one to the builds before, which took a name for the oldest collation of a
    /// user's that has it, whatever schema stood before it (`old_collations::meant`), and which.
    fn namesakes(&self, uses: &Decisions) -> Vec<String> {
        let first = |name: &str| self.cat.collations.values().find(|d| d.name == name);
        let shown = |d: &crate::types::collation::CollationDef| format!("{}.{}", super::quote_ident(self.cat.schema_name(d.namespace)), super::quote_ident(&d.name));
        let mut out: Vec<String> = (uses.objects().filter(|o| o.0 == super::depend::COLLATION))
            .filter_map(|o| self.cat.collations.get(&o.1))
            .filter_map(|d| first(&d.name).filter(|f| f.oid != d.oid).map(|f| format!("{} was {}", shown(d), shown(f))))
            .collect();
        out.extend(uses.builtin_collations().filter_map(|name| first(name).map(|f| format!("pg_catalog.{} was {}", super::quote_ident(name), shown(f)))));
        out.sort();
        out.dedup();
        out
    }

    /// The dates of `uses` that are others by the order of day, month and year, the intervals that are by the IntervalStyle, and
    /// which: '03/04/2026', '-1 2:00:00'.
    fn by_order(&self, uses: &Decisions, under: &FormatCtx) -> Vec<String> {
        self.values_by_order(uses, under).into_iter().map(|(text, values)| format!("'{text}' is {}", values.join(" or "))).collect()
    }

    /// `by_order`: each literal, and the values it can have.
    fn values_by_order(&self, uses: &Decisions, under: &FormatCtx) -> Vec<(String, Vec<String>)> {
        let plain = FormatCtx::default();
        let mut out = Vec::new();
        for (ty, typmod, text, _) in uses.values() {
            let Some(ty) = DataType::from_oid(ty).filter(|t| matches!(t.category(), Category::DateTime | Category::Timespan)) else { continue };
            let ty = if let DataType::Interval(_) = ty { DataType::Interval(typmod) } else { ty };
            let read = readings(text, &ty, under);
            if read.len() > 1 {
                out.push((text.to_string(), read.iter().map(|r| format_value(&r.0, &ty, &plain)).collect()));
            }
        }
        out
    }

    /// `by_order` of what policy `def` of table `t` reads through views, generated columns, SQL-standard bodies, functions'
    /// defaults and domains' CHECKs, at any depth.
    fn by_order_below(&mut self, t: &Arc<Table>, def: &Def) -> Vec<String> {
        use super::depend::{OPERATOR, PROC, REL, TYPE};
        let (mut seen, mut read, mut out) = (HashSet::new(), HashSet::new(), Vec::new());
        // (Each with the table it is over.)
        let mut todo: Vec<(Option<Arc<Table>>, Def)> = vec![(Some(t.clone()), def.clone())];
        while let Some((over, def)) = todo.pop() {
            let mut found: Vec<(u32, String, Option<Arc<Table>>, Def)> = Vec::new();
            for (t, i) in self.generated_read(over.as_ref(), &def) {
                if let Some(d) = t.columns[i].generated.as_ref().filter(|_| read.insert((t.oid, i))) {
                    let name = format!("column {} of {}", super::quote_ident(&t.columns[i].name), Self::named(&self.cat, "table", t.schema, &t.name));
                    found.push((t.owner, name, Some(t.clone()), d.clone()));
                }
            }
            let mut left: Vec<(u32, u32)> = def.uses.objects().collect();
            while let Some((class, oid)) = left.pop() {
                if !seen.insert((class, oid)) {
                    continue;
                }
                match class {
                    REL => {
                        if let Some(v) = self.cat.views.get(&oid) {
                            found.push((v.owner, Self::named(&self.cat, "view", v.schema, &v.name), None, v.query.clone()));
                        }
                    }
                    PROC => {
                        let Some(f) = self.cat.functions.get(&oid) else { continue };
                        if let Some(a) = &f.agg {
                            left.extend([a.transfn, a.finalfn, a.combinefn, a.mtransfn, a.minvtransfn, a.mfinalfn].map(|p| (PROC, p)));
                        }
                        left.extend(f.ret_domain.map(|d| (TYPE, d)));
                        let body = f.sql_body.is_some().then(|| Def { sql: f.body.to_string(), uses: f.uses.clone() });
                        for d in body.into_iter().chain(f.defaults.iter().flatten().cloned()) {
                            found.push((f.owner, Self::named(&self.cat, "function", f.schema, &f.name), None, d));
                        }
                    }
                    TYPE => {
                        // (A row's fields of such a domain too.)
                        left.extend(self.cat.composite_domains.get(&oid).into_iter().flat_map(|m| m.values()).map(|d| (TYPE, *d)));
                        if let Some(t) = self.cat.rowtype_rel(oid).and_then(|(rel, _)| self.cat.tables.get(&rel)) {
                            left.extend(t.live_columns().filter_map(|(_, c)| c.domain).map(|d| (TYPE, d)));
                        }
                        let Some(d) = self.cat.domains.get(&oid).or_else(|| self.cat.domains.values().find(|d| d.array_oid == oid)) else { continue };
                        left.extend(d.parent.iter().chain(&d.base_domain).map(|o| (TYPE, *o)));
                        for (_, c) in &d.checks {
                            found.push((d.owner, Self::named(&self.cat, "domain", d.schema, &d.name), None, c.clone()));
                        }
                    }
                    OPERATOR => left.extend(self.cat.operators.get(&oid).map(|o| (PROC, o.func))),
                    _ => {}
                }
            }
            for (owner, name, over, def) in found {
                let under = self.settings_of(owner);
                out.extend(self.by_order(&def.uses, &under).into_iter().map(|d| format!("{d}, in {name}")));
                todo.push((over, def));
            }
        }
        out
    }

    /// The generated columns that `def`, of table `over` if it is of one, reads, its partitions' and children's of them too: all of a
    /// table's where its text reads whole rows or has a star.
    fn generated_read(&self, over: Option<&Arc<Table>>, def: &Def) -> Vec<(Arc<Table>, usize)> {
        let mut out: Vec<(Arc<Table>, usize)> = Vec::new();
        let mut add = |t: &Arc<Table>, name: Option<&str>| {
            let mut tables = vec![t.oid];
            while let Some(oid) = tables.pop() {
                let Some(t) = self.cat.tables.get(&oid) else { continue };
                out.extend(t.live_columns().filter(|(_, c)| c.generated.is_some() && name.is_none_or(|n| n == c.name)).map(|(i, _)| (t.clone(), i)));
                tables.extend(self.cat.children(oid));
            }
        };
        let mut all = false;
        for c in def.uses.columns_read() {
            let Some(c) = c else {
                all = true;
                continue;
            };
            match (c.number, over) {
                (Some((rel, n)), _) => {
                    if let Some(t) = self.cat.tables.get(&rel)
                        && let Some(c) = usize::try_from(n - 1).ok().and_then(|i| t.columns.get(i))
                    {
                        add(t, Some(&c.name));
                    }
                }
                (None, Some(t)) if c.own => add(t, c.name.as_deref()),
                _ => {}
            }
        }
        let star = || {
            let trees = crate::sql::parse::parse(&def.sql).or_else(|_| crate::sql::parse::parse(&format!("select {}", def.sql)));
            trees.is_ok_and(|t| {
                t.iter().filter_map(|s| s.stmt.as_deref()).any(|n| crate::sql::nodewalk::any(n, &mut |n| matches!(n.node, Some(NodeEnum::AStar(_)))))
            })
        };
        if all || def.sql.contains('*') && star() {
            for t in def.uses.objects().filter(|o| o.0 == super::depend::REL).filter_map(|o| self.cat.tables.get(&o.1)).chain(over) {
                add(t, None);
            }
        }
        out
    }

    /// Bind `sql` with names without a schema looked for in `path`, leaving `hidden` functions and
    /// operators and `casts` out.
    fn read(&self, (owner, under): (u32, &FormatCtx), shape: Shape, sql: &str, path: &[String], (hidden, casts): (&HashSet<u32>, &HashSet<u32>)) -> Result<Decisions> {
        let mut cat = self.cat.clone();
        for c in casts {
            cat.casts.remove(c);
        }
        let cat = Arc::new(cat);
        let base = self.ctx.child_with_path(self.ctx.params, super::names::SearchPath::engine(path.to_vec()));
        let ctx = base.child_over(cat.clone()).reading_as(under);
        let _hide = super::seal::hide(hidden.clone());
        let mut b = Binder::new(&ctx, Vec::new());
        b.cat = cat.clone();
        crate::sql::binder::note_catalog(&cat);
        (b.skip_procs, b.nothing_runs, b.unplanned, b.closed_bodies) = (true, true, true, true);
        b.body_here = matches!(shape, Shape::Body(_));
        // (Another definition that can't be told, an index of its table say, is no fault of this one.)
        b.following = true;
        shape.try_bind(&mut b, sql)?;
        let Mode::Record(mut uses) = shape.every_way(&ctx, &cat, sql, true, Mode::Record(Decisions::recording()))? else {
            return Err(crate::error::internal("definition not recorded"));
        };
        // (`pg_catalog.lower` is how the old reading has a bare `lower`.)
        uses.also_bare();
        // This build asks more, and otherwise. What the old one found stands; a user's function or operator of
        // the name of a built-in's that it meant is no answer here either.
        let theirs: HashSet<u32> = uses.users().map(|(_, oid)| oid).collect();
        let builtin: HashSet<String> = uses.builtins().filter_map(|a| a.bare().map(str::to_string)).collect();
        let namesakes = (cat.functions.values().map(|f| (f.oid, &f.name))).chain(cat.operators.values().map(|o| (o.oid, &o.name)));
        let namesakes = namesakes.filter(|(oid, name)| builtin.contains(*name) && !theirs.contains(oid)).map(|x| x.0);
        let _hide = super::seal::hide(hidden.iter().copied().chain(namesakes).collect());
        let Mode::Record(new) = shape.every_way(&ctx, &cat, sql, false, Mode::Record(Decisions::recording()))? else {
            return Err(crate::error::internal("definition not recorded"));
        };
        let mut asked = new.answered_as(&uses).unwrap_or_else(|| new.clone());
        asked.casts.extend(new.casts.iter().filter(|c| !uses.casts.contains(c)).copied());
        let uses = asked;
        self.decisive(&cat, owner, &uses, path)?;
        // It must be all this build asks.
        crate::sql::binder::decisions::take_missed();
        shape.every_way(&ctx, &cat, sql, false, uses.stored())?;
        match crate::sql::binder::decisions::take_missed() {
            Some(m) => Err(crate::error::internal(m)),
            None => Ok(uses),
        }
    }

    /// Whether a function or an operator of a user's could have been taken for the built-in that `ask` means, by someone
    /// with its schema before pg_catalog on their path.
    fn shadowed(&self, ask: &Ask) -> bool {
        // (By the kind of type: `v || 'x'` of a varchar finds one for text. A composite is a record as well, and an implicit
        // cast makes a value fit any type.)
        let implicit = |from: u32, to: u32| self.cat.casts.values().any(|c| c.context == 'i' && (c.source, c.target) == (from, to));
        let fits = |p: &DataType, given: u32| {
            p.is_polymorphic()
                || p.oid() == given
                || given == DataType::Unknown.oid()
                || !matches!(p, DataType::Base(_)) && DataType::from_oid(given).is_some_and(|t| t.category() == p.category())
                || matches!(p, DataType::Record) && given >= super::FIRST_USER_OID
                || implicit(given, p.oid())
        };
        if ask.bare().is_none() {
            return false;
        }
        match ask {
            Ask::Routine { name, args, .. } => self.cat.functions_named(name).any(|f| f.args.len() == args.len() && f.args.iter().zip(args).all(|(p, i)| fits(&p.1, i.0))),
            Ask::Operator { name, left, right, .. } => self.cat.operators.values().any(|o| {
                o.name == *name && o.left.is_some() == left.is_some() && fits(&o.right, right.0) && o.left.iter().zip(left).all(|(p, i)| fits(p, i.0))
            }),
            _ => false,
        }
    }

    /// The users' functions or operators, but for `not`, that a call or an operator expression could name that
    /// take just the types it has: the owner of each.
    fn for_these_types(&self, ask: &Ask, not: u32) -> Vec<u32> {
        let there = |schema: &Option<String>, s: u32| schema.as_deref().is_none_or(|n| self.cat.schema_name(s) == n);
        match ask {
            Ask::Routine { schema, name, args, .. } => {
                let same = |x: &Function| x.args.len() == args.len() && x.args.iter().zip(args).all(|(a, i)| a.1.oid() == i.0);
                (self.cat.functions_named(name)).filter(|x| x.oid != not && there(schema, x.schema) && same(x)).map(|x| x.owner).collect()
            }
            Ask::Operator { schema, name, left, right } => {
                let same = |x: &super::Operator| x.left.as_ref().map(|t| t.oid()) == left.as_ref().map(|i| i.0) && x.right.oid() == right.0;
                (self.cat.operators.values()).filter(|x| x.oid != not && x.name == *name && there(schema, x.schema) && same(x)).map(|x| x.owner).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The objects of roles that are neither `owner` nor superusers that `uses` calls, for what is said; an
    /// error when one is called where the owner or a superuser has one for just these types.
    fn of_others(&self, owner: u32, uses: &Decisions) -> Result<Vec<String>> {
        let trusted = |role: u32| role == owner || self.cat.is_superuser(role);
        let mut said: Vec<String> = Vec::new();
        for (ask, oid, what) in self.untrusted(owner, uses) {
            if self.for_these_types(&ask, oid).into_iter().any(trusted) {
                return Err(undecided(format!("{what} would be used instead of one the owner or a superuser made for the same types")));
            }
            if !said.contains(&what) {
                said.push(what);
            }
        }
        Ok(said)
    }

    /// The functions, operators and casts among what a definition of `owner`'s uses that are neither its owner's nor a
    /// superuser's: the question, the oid, and how to say it.
    fn untrusted(&self, owner: u32, uses: &Decisions) -> Vec<(Ask, u32, String)> {
        let mut out = Vec::new();
        for (ask, oid) in uses.users() {
            let by = match ask {
                Ask::Routine { .. } | Ask::Cast { .. } => self.cat.functions.get(&oid).map(|f| f.owner),
                Ask::Operator { .. } => self.cat.operators.get(&oid).map(|o| o.owner),
                _ => None,
            };
            if let Some(by) = by.filter(|by| *by != owner && !self.cat.is_superuser(*by)) {
                let role = self.cat.roles.get(&by).map_or_else(|| by.to_string(), |r| super::quote_ident(&r.name));
                out.push((ask.clone(), oid, format!("{} of role {role}", ask.name())));
            }
        }
        out
    }

    /// Whether a cast made after the definition `made`, of what `sql` says at `shape`, can be one of its: between types that were
    /// there before it, or that its table or its text has. (An extension's come with its type, and are nobody else's.)
    fn casts_concerned(&self, shape: Shape, sql: &str, made: u32) -> bool {
        let table = if let Shape::At(p) = shape { p.table() } else { None };
        let has = |ty: u32| {
            ty <= made
                || table.is_some_and(|t| t.columns.iter().any(|c| c.ty.oid() == ty || c.domain == Some(ty) || matches!(&c.ty, DataType::Array(e) if e.oid() == ty)))
                || self.cat.user_type_name(ty).is_none_or(|n| sql.contains(n.1))
        };
        made != 0 && self.cat.casts.values().any(|c| c.oid > made && has(c.source) && has(c.target))
    }

    /// What a definition that means `uses` can't have been made with, for it is younger: of `made_later`, or a cast made after
    /// `casts`.
    fn younger(&self, uses: &Decisions, made_later: &HashSet<u32>, casts: Option<u32>) -> Vec<String> {
        let mut out: Vec<String> = (uses.users().filter(|(ask, oid)| matches!(ask, Ask::Routine { .. } | Ask::Operator { .. }) && made_later.contains(oid))).map(|(ask, _)| ask.name()).collect();
        let since = |c: &super::userobj::Cast| casts.is_some_and(|made| c.oid > made);
        let by = |c: &super::userobj::Cast| uses.casts.iter().any(|x| (x.0, x.1) == (c.source, c.target)) || uses.users().any(|(ask, oid)| matches!(ask, Ask::Cast { .. }) && c.func == oid);
        if self.cat.casts.values().any(|c| since(c) && by(c)) {
            out.push("a cast".into());
        }
        out.sort();
        out.dedup();
        out
    }

    /// What a definition that means `uses` was calling in the end, `last`, of what was made after it: `made_later`, or by a cast
    /// made since (of a function that may be older).
    fn called_since(&self, uses: &Decisions, last: &Decisions, made_later: &HashSet<u32>) -> Vec<String> {
        let own: HashSet<u32> = uses.users().map(|(_, oid)| oid).collect();
        let mut out: Vec<String> = (last.users().filter(|(ask, oid)| !own.contains(oid) && (made_later.contains(oid) || matches!(ask, Ask::Cast { .. }))))
            .map(|(ask, _)| ask.name())
            .collect();
        if last.casts.iter().any(|c| !uses.casts.contains(c)) {
            out.push("a cast".into());
        }
        out.sort();
        out.dedup();
        out
    }

    /// The users' functions and operators that `uses` calls and `other` doesn't, with what they take.
    fn called_besides(&self, uses: &Decisions, other: &Decisions) -> Vec<String> {
        let theirs: HashSet<u32> = other.users().map(|(_, oid)| oid).collect();
        let shown = |t: &DataType, domain: Option<u32>| self.cat.format_type(t, domain, &[]);
        let mut out: Vec<String> = (uses.users().filter(|(_, oid)| !theirs.contains(oid)))
            .filter_map(|(ask, oid)| match ask {
                Ask::Routine { .. } => {
                    let f = self.cat.functions.get(&oid)?;
                    let args: Vec<String> = f.args.iter().enumerate().map(|(i, (_, t))| shown(t, f.arg_domain(i))).collect();
                    Some(format!("{}({})", self.cat.qualified_name(f.schema, &f.name, &[]), args.join(", ")))
                }
                Ask::Operator { .. } => {
                    let o = self.cat.operators.get(&oid)?;
                    let left = o.left.as_ref().map_or("NONE".to_string(), |t| shown(t, None));
                    Some(format!("{}({left}, {})", o.name, shown(&o.right, None)))
                }
                _ => None,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Whether `sql` may name one of `hidden`.
    fn others_named(&self, hidden: &HashSet<u32>, sql: &str) -> bool {
        let named = |oid: &u32| self.cat.functions.get(oid).map(|f| f.name.as_str()).or_else(|| self.cat.operators.get(oid).map(|o| o.name.as_str()));
        hidden.iter().filter_map(named).any(|name| sql.contains(name))
    }

    /// An error if what a definition uses of another role could be somebody else's as well: `read` binds it without the
    /// given objects, all of that role's with the names it uses, and that works too.
    fn contested(&self, owner: u32, uses: &Decisions, read: impl Fn(&HashSet<u32>) -> Result<Decisions>) -> Result<()> {
        let theirs = self.untrusted(owner, uses);
        // (A cast is the only one between its types.)
        for (_, oid, what) in theirs.iter().filter(|x| !matches!(x.0, Ask::Cast { .. })) {
            let of = |oid: &u32| {
                let f = self.cat.functions.get(oid).map(|f| (f.owner, &f.name));
                f.or_else(|| self.cat.operators.get(oid).map(|o| (o.owner, &o.name)))
            };
            let Some(it) = of(oid) else { continue };
            let hidden = self.cat.functions.values().map(|f| f.oid).chain(self.cat.operators.values().map(|o| o.oid)).filter(|x| of(x) == Some(it)).collect();
            if let Ok(uses) = read(&hidden) {
                let or = self.untrusted(owner, &uses).into_iter().map(|x| x.2).find(|w| w != what).unwrap_or_else(|| "another object of the name".into());
                return Err(undecided(format!("it can mean {what}, and {or} as well. Make it again (CREATE OR REPLACE, or DROP and CREATE), or give the one that is meant to its owner (ALTER .. OWNER TO)")));
            }
        }
        Ok(())
    }

    /// Whether every user's object found by a name without a schema is the only one of the name, and one
    /// the owner of the definition can be taken to have meant.
    fn decisive(&self, cat: &Catalog, owner: u32, uses: &Decisions, path: &[String]) -> Result<()> {
        // (One kept as typed: what the owner's own path finds is what it says.)
        if path.is_empty() || TYPED.get() && *path == self.own_path(owner)[..] {
            return Ok(());
        }
        for (ask, oid) in uses.users() {
            let Some(name) = ask.bare() else { continue };
            let mut schemas = cat.schemas_with(ask, name);
            // (Whoever makes a type of the name doesn't make another's definition doubtful.)
            if matches!(ask, Ask::Type { .. }) {
                let theirs = |s: &u32| cat.type_by_typname(*s, name).and_then(|t| cat.type_owner(t)).is_some_and(|by| by == owner || cat.is_superuser(by));
                if schemas.iter().any(theirs) {
                    schemas.retain(theirs);
                }
            }
            if schemas.len() > 1 || ask.is_call() && crate::sql::binder::pin::builtin_function(name) {
                let all: Vec<&str> = schemas.iter().map(|s| cat.schema_name(*s)).collect();
                return Err(undecided(format!("{} is stored without its schema, and more than one object has the name (schemas {})", ask.name(), all.join(", "))));
            }
            let by = match ask {
                Ask::Routine { .. } => cat.functions.get(&oid).map(|f| f.owner),
                Ask::Operator { .. } => cat.operators.get(&oid).map(|o| o.owner),
                Ask::Collation { .. } => cat.collations.get(&oid).map(|c| c.owner),
                Ask::Relation { .. } => (cat.tables.get(&oid).map(|t| t.owner)).or_else(|| cat.views.get(&oid).map(|v| v.owner)),
                _ => cat.type_owner(oid),
            };
            if !by.is_some_and(|by| by == owner || cat.is_superuser(by)) {
                return Err(undecided(format!("{} is stored without its schema, and only another role's object has the name", ask.name())));
            }
        }
        Ok(())
    }

    /// `d`, of `owner`'s definition `what`, the object with the oid `made`, with what its names mean.
    fn one(&mut self, owner: u32, made: u32, what: &dyn Fn(&Catalog) -> String, shape: Shape, d: &mut Def) -> Result<()> {
        if d.has_table() {
            return Ok(());
        }
        if let Shape::At(p) = shape
            && let Some(t) = p.table().filter(|_| p.own_columns_only() && d.sql.contains('*'))
            && let Ok(mut n) = shape.parse(&d.sql, true)
            && crate::sql::binder::place::write_out_stars(t, &mut n)
        {
            d.sql = ast::deparse_expr(&n)?;
        }
        // (A rule's `VALUES (new.*)` too.)
        if let Shape::Rule(t, _, _, false) = shape
            && d.sql.contains('*')
            && let Ok(mut n) = shape.parse(&d.sql, true)
        {
            let was = n.clone();
            crate::sql::binder::rules::expand_old_new_star(&mut n, t);
            if n != was {
                d.sql = ast::deparse_stmt(&n)?;
            }
        }
        let others = self.others(owner);
        let under = self.settings_of(owner);
        let later = |oid: &&u32| made != 0 && **oid > made;
        let made_later: HashSet<u32> = (self.cat.functions.values().map(|f| &f.oid)).chain(self.cat.operators.values().map(|o| &o.oid)).filter(later).copied().collect();
        let casts_later: HashSet<u32> = self.cat.casts.values().map(|c| &c.oid).filter(later).copied().collect();
        let early: HashSet<u32> = others.0.union(&made_later).copied().collect();
        let early_casts: HashSet<u32> = others.1.union(&casts_later).copied().collect();
        // (Its owner's and a superuser's first: a type of the name in one of anybody else's stands behind.)
        let mut everywhere: Vec<_> = self.cat.schemas.values().filter(|s| s.oid >= super::FIRST_USER_OID || s.name == "public").collect();
        everywhere.sort_by_key(|s| s.owner != owner && !self.cat.is_superuser(s.owner) && s.name != "public");
        let everywhere: Vec<String> = everywhere.into_iter().map(|s| s.name.clone()).collect();
        // (One kept as it was typed: by its owner's path; then like the others, wherever a name is that can be only one's.)
        let typed: Vec<String> = if TYPED.get() { self.own_path(owner) } else { Vec::new() };
        let none = HashSet::new();
        // What its owner or a superuser made comes first, before what was made since, then with that: another role may have put
        // an object that matches better beside theirs. Then what the definition has been calling, whoever's it is, if that can
        // be nobody else's (`contested`). By names without a schema only what its owner or a superuser made.
        let ways: [(&[String], (&HashSet<u32>, &HashSet<u32>)); 6] = [
            (&typed, (&early, &early_casts)),
            (&typed, (&others.0, &others.1)),
            (&typed, (&made_later, &casts_later)),
            (&typed, (&none, &none)),
            (&everywhere, (&early, &early_casts)),
            (&everywhere, (&others.0, &others.1)),
        ];
        let mut why: Option<crate::error::Error> = None;
        let mut found = None;
        // (Then with an aggregate of whoever's, the only one of its name: like a function's, there is no other it can be.)
        let trusted = self.aggregates(owner);
        let sole = self.sole(owner).into_iter().filter(|oid| made == 0 || *oid < made);
        let any: Rc<HashSet<u32>> = Rc::new(trusted.iter().copied().chain(sole).collect());
        'found: for aggregates in [trusted.clone(), any.clone()].into_iter().take(1 + usize::from(any.len() > trusted.len())) {
            AGGREGATES.set(aggregates);
            why = None;
            let mut seen_whole = None;
            for (way, (path, sets)) in ways.into_iter().enumerate() {
                let read = self.read((owner, &under), shape, &d.sql, path, sets).and_then(|uses| {
                    let of_others = self.of_others(owner, &uses)?;
                    if way == 2 || way == 3 {
                        self.contested(owner, &uses, |hidden| self.read((owner, &under), shape, &d.sql, path, (&sets.0.union(hidden).copied().collect(), sets.1)))?;
                    }
                    Ok((of_others, uses))
                });
                match read {
                    Ok(r) => {
                        if way < 2 && self.others_named(&others.0, &d.sql) {
                            // (What the older version may have called instead, for its owner to know.)
                            let before = self.read((owner, &under), shape, &d.sql, path, (&made_later, &casts_later));
                            let instead = before.map_or_else(|_| Vec::new(), |uses| self.untrusted(owner, &uses));
                            if !instead.is_empty() {
                                let of: Vec<String> = instead.iter().map(|(_, _, what)| what.clone()).collect();
                                // (Theirs was there first: theirs may be meant. By the oids: a definition has a higher one than
                                // what it was made with, but one that was replaced since, which can't be told either.)
                                if way == 1 {
                                    why = Some(undecided(format!("it can mean {}, and what its owner or a superuser made of the name since. Make it again (CREATE OR REPLACE, or DROP and CREATE)", of.join(", "))));
                                    break;
                                }
                                // (What it computed before, theirs computed.)
                                self.doubted = true;
                                self.tell_of(shape, what(&self.cat), format!("is taken to mean what its owner or a superuser made, not {}", of.join(", ")));
                            }
                        }
                        found = Some((r, (path, sets)));
                        break 'found;
                    }
                    // (Why the last way failed says most, but for objects of others'.)
                    Err(e) if why.as_ref().is_none_or(|w| w.code != UNDECIDED) => {
                        // (With everybody's objects there, what is still missing is what is missing.)
                        if way == 3 {
                            seen_whole = Some(e.clone());
                        }
                        why = Some(e);
                    }
                    Err(_) => {}
                }
                // (Not to be made up for by leaving it out.)
                if way < 4 && why.as_ref().is_some_and(|w| w.code == UNDECIDED) {
                    break;
                }
            }
            if self.cat.names_format > 0 && seen_whole.is_some() && why.as_ref().is_some_and(|w| w.code != UNDECIDED) {
                why = seen_whole;
            }
        }
        let Some(((of_others, mut uses), read_so)) = found else {
            let why = why.map_or_else(String::new, |e| e.message.to_string());
            if matches!(shape, Shape::View(_)) && why.contains("specified in USING clause")
                && let Some(sql) = mended(&d.sql)
            {
                d.sql = sql;
                return self.one(owner, made, what, shape, d);
            }
            self.untold(what(&self.cat), &why, Some(shape), d);
            return Ok(());
        };
        if !of_others.is_empty() {
            self.tell_of(shape, what(&self.cat), format!("goes on using {}", of_others.join(", ")));
        }
        // (What was computed under another collation is looked at.)
        let collations = self.namesakes(&uses);
        if !collations.is_empty() {
            self.doubted = true;
            self.tell_of(shape, what(&self.cat), format!("the version before took the first collation of a name for every one: {}", collations.join(", ")));
        }
        // (The builds before found a built-in by the path of whoever wrote a row: what theirs would have done is looked at.)
        self.doubted |= uses.builtins().any(|a| self.shadowed(a));
        // (And what was made since the definition, the builds before called instead from then on wherever it fits better: what
        // is stored may be of its making, in an index as well. So it is if that is all there is to mean now: what the
        // definition was made with was dropped since, or has another name.)
        let casts = shape.stores() && self.casts_concerned(shape, &d.sql, made);
        if self.others_named(&made_later, &d.sql) || casts {
            let since = self.read((owner, &under), shape, &d.sql, read_so.0, (&none, &none)).map_or_else(|_| Vec::new(), |last| self.called_since(&uses, &last, &made_later));
            if !since.is_empty() {
                self.doubted = true;
                self.tell_of(shape, what(&self.cat), format!("the version before called {} instead of what it was made with, from when that was made on: it means its own again, but rows and values from then may be the other's work", since.join(", ")));
            }
        }
        let younger = if shape.stores() { self.younger(&uses, &made_later, casts.then_some(made)) } else { Vec::new() };
        if !younger.is_empty() {
            self.doubted = true;
            self.tell_of(shape, what(&self.cat), format!("means {}, which was made after it, for what it was made with is gone: rows and values from before may be the other's work", younger.join(", ")));
        }
        // (VALUE of a domain over a domain was of the base type to the builds before: they called what is made for that.)
        if let Shape::At(Place::Domain(base, Some(_))) = shape
            && let Ok(last) = self.read((owner, &under), Shape::At(Place::Domain(base, None)), &d.sql, read_so.0, read_so.1)
        {
            let was = self.called_besides(&last, &uses);
            if !was.is_empty() {
                self.doubted = true;
                let now = self.called_besides(&uses, &last);
                let wrong = format!("the version before called {} for VALUE, it calls {} now", was.join(", "), now.join(", "));
                self.know(what(&self.cat), wrong, "cast VALUE to its base type in it to keep the other");
            }
        }
        // (Before format 1 a bare name could be a user's: it is the built-in's from now on.)
        if self.cat.names_format == 0 {
            // (One that takes just these types: any other would have been weighed against the built-in's.)
            let mut users: Vec<String> = uses.builtins().filter(|a| a.bare().is_some() && !self.for_these_types(a, 0).is_empty()).map(Ask::name).collect();
            users.dedup();
            if !users.is_empty() {
                self.tell_of(shape, what(&self.cat), format!("is taken to mean the built-in {}, where a user's has the name too", users.join(", ")));
            }
        }
        if has_natural(shape, &d.sql) {
            match self.joined((owner, &under), shape, &d.sql, read_so, &uses) {
                Some((sql, now)) => (d.sql, uses) = (sql, now),
                None => self.know(what(&self.cat), "keeps a NATURAL JOIN that could not be written with its columns".into(), "make it again before one of them is renamed"),
            }
        }
        // (Whom a policy lets see what isn't guessed: everything else takes its owner's order, and says so.)
        if let Shape::At(Place::Policy(_)) = shape {
            let dates = self.by_order(&uses, &under);
            if !dates.is_empty() {
                self.two = self.values_by_order(&uses, &under);
                self.untold(what(&self.cat), &of_two_meanings(&dates), Some(shape), d);
                return Ok(());
            }
        }
        // ('now' and the like: older builds read them again at each use. That goes on, but where it has to be immutable.)
        let clocked = self.clocked(&uses, &under);
        if !clocked.is_empty() {
            let words = clocked.iter().map(|c| format!("'{}'", c.1)).collect::<Vec<_>>().join(", ");
            if !shape.is_frozen() {
                let live = (!std::mem::replace(&mut self.living, true)).then(|| self.lived((owner, &under), shape, &d.sql, read_so, &uses, &clocked)).flatten();
                let Some(sql) = live else {
                    self.living = false;
                    self.untold(what(&self.cat), &format!("it read {words} again at each use, and where that can't be told. Make it again with now() or CURRENT_DATE"), Some(shape), d);
                    return Ok(());
                };
                self.know(what(&self.cat), format!("read {words} again at each use, and goes on doing so: it says now() or CURRENT_DATE instead"), "");
                d.sql = sql;
                let r = self.one(owner, made, what, shape, d);
                self.living = false;
                return r;
            }
            let values = clocked.iter().map(|c| format!("'{}' is {}", c.1, c.2)).collect::<Vec<_>>().join(", ");
            self.doubted = true;
            self.know(what(&self.cat), format!("read {words} again at each use, and can't go on doing so. For good from now on, {values}"), MAKE_AGAIN);
        }
        let doubtful: Vec<String> = self.doubtful(&uses, &under).into_iter().filter(|x| !clocked.iter().any(|c| x.starts_with(&format!("'{}' as ", c.1)))).collect();
        if !doubtful.is_empty() {
            self.doubted = true;
            let by = format!("TimeZone {}, DateStyle order {:?}", under.tz.name(), under.date_style.order);
            let wrong = format!("is taken to mean {}, by its owner's settings here ({by})", doubtful.join(", "));
            match shape {
                // (Who sees which rows depends on it.)
                Shape::At(Place::Policy(_)) => {
                    let object = what(&self.cat);
                    self.cat.tell(Class::Access, object, wrong, "", MAKE_AGAIN);
                }
                _ => self.know(what(&self.cat), wrong, MAKE_AGAIN),
            }
        }
        d.uses = Arc::new(uses);
        Ok(())
    }

    /// `object`'s definition `d` is one that nobody can tell the meaning of. (Said with the object when it is used or printed.)
    fn untold(&mut self, object: String, why: &str, shape: Option<Shape>, d: &mut Def) {
        d.uses = Arc::new(Decisions::broken(format!("{object}: {why}")));
        // (pg_dump has a CHECK that is NOT VALID and an index behind the data, and a default restores and fails when it is used,
        // `ruleutils::stand_in`. But rows aren't written without what these compute.)
        let (until, mend) = match shape {
            Some(Shape::At(Place::Generated(t, _, name))) if t.columns.iter().any(|c| c.name == *name && !c.dropped && !c.virtual_gen) => {
                (NONE_OF_ITS_ROWS, "ALTER TABLE .. ALTER COLUMN .. SET EXPRESSION AS (..), or DROP EXPRESSION, which keeps the values")
            }
            Some(Shape::At(Place::Generated(..))) => ("whatever uses it fails", "ALTER TABLE .. ALTER COLUMN .. SET EXPRESSION AS (..), with the CHECKs that read it dropped before and made again after"),
            Some(Shape::At(Place::Key(_))) if object.starts_with("table ") => {
                (NONE_OF_ITS_ROWS, "make the table again, and move the rows there from each partition (INSERT .. SELECT from the partition, for the table itself can't be read)")
            }
            _ => ("whatever uses it fails", "make it again"),
        };
        self.cat.tell(Class::Refused, object, format!("what it means can't be told: {why}"), until, mend);
    }

    /// Told of a definition that means something else than what the version before took it for: whom a policy shows what depends
    /// on it.
    fn tell_of(&mut self, shape: Shape, object: String, wrong: String) {
        let class = if let Shape::At(Place::Policy(_)) = shape { Class::Access } else { Class::Known };
        self.cat.tell(class, object, wrong, "", MAKE_AGAIN);
    }

    /// Told as `Class::Known`.
    fn know(&mut self, object: String, wrong: String, mend: &str) {
        self.cat.tell(Class::Known, object, wrong, "", mend);
    }

    fn named(cat: &Catalog, kind: &str, schema: u32, name: &str) -> String {
        format!("{kind} {}.{}", super::quote_ident(cat.schema_name(schema)), super::quote_ident(name))
    }

    /// `one` of an argument's or a domain's default: the builds before kept its text as it was typed, and found its bare names
    /// by the path of whoever used it. (All other kinds they kept with the schemas of users' objects.)
    fn as_typed(&mut self, owner: u32, made: u32, what: &dyn Fn(&Catalog) -> String, place: Place, d: &mut Def) -> Result<()> {
        TYPED.set(true);
        let r = self.one(owner, made, what, Shape::At(place), d);
        TYPED.set(false);
        r
    }

    fn domains(&mut self) -> Result<()> {
        // (information_schema's too: its views are of them.)
        for d in self.cat.domains.values().cloned().collect::<Vec<_>>() {
            let mut n = (*d).clone();
            let what = |cat: &Catalog| Self::named(cat, "domain", d.schema, &d.name);
            if let Some(def) = &mut n.default {
                self.as_typed(d.owner, d.oid, &what, Place::Default(&d.base, &d.name), def)?;
            }
            for (name, def) in &mut n.checks {
                let made = d.con_oids.iter().find(|c| c.0 == *name).map_or(d.oid, |c| c.1);
                self.doubted = false;
                self.one(d.owner, made, &what, Shape::At(Place::Domain(&d.base, d.over())), def)?;
                self.doubted |= self.otherwise.1.contains(&d.oid);
                // (As a table's. NOT VALID, a dump makes it after the data: values that break it don't stop its restore.)
                if (def.uses.is_broken() || self.doubted) && !n.invalid.contains(name) {
                    n.invalid.push(name.clone());
                    // (`Engine::validate_again` looks at the values.)
                    if !def.uses.is_broken() {
                        self.cat.recollated.insert(made, Doubt::Own);
                    }
                }
            }
            self.cat.domains.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    fn functions(&mut self) -> Result<()> {
        for f in self.cat.functions.values().filter(|f| f.defaults.iter().any(Option::is_some)).cloned().collect::<Vec<_>>() {
            let mut n = (*f).clone();
            let what = |cat: &Catalog| Self::named(cat, "function", f.schema, &f.name);
            for (i, def) in n.defaults.iter_mut().enumerate() {
                if let Some(def) = def {
                    self.as_typed(f.owner, f.oid, &what, Place::arg(&f, i), def)?;
                }
            }
            self.cat.functions.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    /// `stale` of the catalog that is upgraded.
    fn stale(&mut self, t: &Table, i: usize, doubt: Doubt) {
        stale(&mut self.cat, t, i, doubt);
    }

    /// Whether `sql`, over table `t`, reads a column that compares otherwise now than some rows were written under, or may
    /// (`old_collations::compared_otherwise`); `known`: one whose collation is there no more, or one of several.
    fn compares_otherwise(&self, t: &Table, sql: &str, known: bool) -> bool {
        let Some(columns) = self.otherwise.0.get(&t.oid) else { return false };
        let mut words = Vec::new();
        super::relindex::words_in(sql, &mut words);
        // (By the table's name its row as a whole is read.)
        let whole = words.contains(&t.name.to_ascii_lowercase());
        let read = |name: &str| {
            let mut parts = Vec::new();
            super::relindex::words_in(name, &mut parts);
            parts.iter().all(|w| words.contains(w))
        };
        columns.iter().any(|(name, sure)| (*sure || !known) && (whole || read(name)))
    }

    fn table(&mut self, t: &Arc<Table>) -> Result<Table> {
        let mut n = (**t).clone();
        let what = |cat: &Catalog| Self::named(cat, "table", t.schema, &t.name);
        // (The generated columns that a restore may compute otherwise than they are.)
        let mut stale = Vec::new();
        for (i, c) in t.columns.iter().enumerate().filter(|(_, c)| !c.dropped) {
            let to = &mut n.columns[i];
            let what = |cat: &Catalog| format!("column {} of table {}.{}", super::quote_ident(&c.name), super::quote_ident(cat.schema_name(t.schema)), super::quote_ident(&t.name));
            self.doubted = false;
            for def in to.default.iter_mut().chain(&mut to.generated) {
                self.one(t.owner, c.def_oid, &what, Shape::At(Place::column(t, i)), def)?;
            }
            self.doubted |= to.generated.as_ref().is_some_and(|d| self.compares_otherwise(t, &d.sql, !c.virtual_gen));
            if to.generated.as_ref().is_some_and(|d| self.doubted || d.uses.is_broken()) {
                stale.push(i);
                self.stale(t, i, Doubt::Own);
            }
            if self.doubted && c.virtual_gen {
                self.virtually.insert(t.oid);
            }
            // (Left as they are: a value may be old on purpose, its function replaced since.)
            if let Some(def) = to.generated.as_ref().filter(|d| self.doubted && !c.virtual_gen && !d.uses.is_broken()) {
                let mut words = Vec::new();
                super::relindex::words_in(&def.sql, &mut words);
                let read = t.columns.iter().filter(|x| !x.dropped && x.generated.is_none() && words.contains(&x.name.to_ascii_lowercase()));
                let again: Vec<String> = read.map(|x| super::quote_ident(&x.name)).map(|x| format!("{x} = {x}")).collect();
                let mend = format!("UPDATE {}.{} SET {}, which computes them again", super::quote_ident(self.cat.schema_name(t.schema)), super::quote_ident(&t.name), again.join(", "));
                self.know(what(&self.cat), "its rows keep the values the version before computed, which may be others than its expression gives now".into(), if again.is_empty() { "" } else { &mend });
            }
        }
        for con in &mut n.constraints {
            match &mut con.kind {
                ConstraintKind::Check { expr, .. } => {
                    self.doubted = false;
                    self.one(t.owner, con.oid, &what, Shape::At(Place::Check(t)), expr)?;
                    self.doubted |= self.compares_otherwise(t, &expr.sql, false) || reads_any(t, &expr.sql, &stale);
                    // (Nobody can say that the rows agree with one that can't be told. And pg_dump writes one that is NOT VALID
                    // after the data, by itself: what fails to be restored is the constraint, not the table.)
                    if expr.uses.is_broken() {
                        con.validated = false;
                    }
                    // (The planner leaves tables out by a valid one: its rows are looked at first, `Engine::validate_again`.)
                    if self.doubted && con.validated {
                        con.validated = false;
                        self.cat.recollated.insert(con.oid, Doubt::Own);
                    }
                }
                ConstraintKind::NotNull { column } if con.validated && stale.contains(column) => {
                    con.validated = false;
                    self.cat.recollated.insert(con.oid, Doubt::Own);
                }
                ConstraintKind::Exclusion { index, ops } => {
                    let columns = self.cat.indexes.get(index).map(|x| x.columns.clone()).unwrap_or_default();
                    for (op, c) in ops.iter_mut().zip(&columns).filter(|(op, _)| !op.has_table()) {
                        let ty = match &c.key {
                            IndexKey::Column(i) => t.columns.get(*i).map(|c| c.ty.clone()),
                            IndexKey::Expr(e) => print::def_tree(self.ctx, Place::Key(t), e).map(|e| e.ty()),
                        };
                        // (Stored as the operator's name alone: the one made with the key's type, as citext's.)
                        let own = ty.as_ref().map(|t| super::system::type_oid(&self.cat, t)).and_then(|o| self.cat.type_schema(o));
                        let made = own.filter(|s| self.cat.operators.values().any(|o| o.schema == *s && o.name == op.sql && Some(&o.right) == ty.as_ref()));
                        let schema = made.map(|s| self.cat.schema_name(s).to_string());
                        op.sql = exclusion_text(&schema.into_iter().chain([op.sql.clone()]).collect::<Vec<_>>());
                        match ty {
                            Some(ty) => self.one(t.owner, con.oid, &what, Shape::At(Place::Exclude(&ty)), op)?,
                            None => op.uses = Arc::new(Decisions::broken("its key can't be bound".into())),
                        }
                    }
                }
                _ => {}
            }
        }
        self.doubted = false;
        for k in n.partkey.iter_mut().flat_map(|k| &mut k.cols) {
            if let Some(def) = &mut k.expr {
                self.one(t.owner, t.oid, &what, Shape::At(Place::Key(t)), def)?;
            }
        }
        // (Its rows went where the sessions' values said: they are looked at.)
        if self.doubted {
            self.cat.recollated.insert(t.oid, Doubt::Own);
        }
        Ok(n)
    }

    fn tables(&mut self) -> Result<()> {
        for t in self.cat.tables.values().cloned().collect::<Vec<_>>() {
            let n = self.table(&t)?;
            self.cat.put_storage(n);
        }
        Ok(())
    }

    fn indexes(&mut self) -> Result<()> {
        for ix in self.cat.indexes.values().cloned().collect::<Vec<_>>() {
            if ix.predicate.is_none() && !ix.columns.iter().any(|c| matches!(c.key, IndexKey::Expr(_))) {
                continue;
            }
            let Some(t) = self.cat.index_table(ix.table) else { continue };
            let mut n = (*ix).clone();
            let what = |cat: &Catalog| Self::named(cat, "index", t.schema, &ix.name);
            self.doubted = false;
            for c in &mut n.columns {
                if let IndexKey::Expr(def) = &mut c.key {
                    self.one(t.owner, ix.oid, &what, Shape::At(Place::Key(&t)), def)?;
                }
            }
            if let Some(def) = &mut n.predicate {
                self.one(t.owner, ix.oid, &what, Shape::At(Place::Predicate(&t)), def)?;
            }
            self.cat.put_index(n);
            // (It has the rows, or the keys, the sessions' values gave: it is built again.)
            if self.doubted {
                self.cat.recollated.insert(ix.oid, Doubt::Own);
            }
        }
        for s in self.cat.statistics.values().filter(|s| !s.exprs.is_empty()).cloned().collect::<Vec<_>>() {
            let Some(t) = self.cat.index_table(s.table) else { continue };
            let mut n = (*s).clone();
            for def in &mut n.exprs {
                self.one(s.owner, s.oid, &|cat| Self::named(cat, "statistics object", s.schema, &s.name), Shape::At(Place::Key(&t)), def)?;
            }
            self.cat.statistics.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    fn views(&mut self) -> Result<()> {
        // (Those a view reads before it.)
        fn after(cat: &Catalog, oid: u32, seen: &mut HashSet<u32>, out: &mut Vec<Arc<ViewDef>>) {
            let Some(v) = cat.views.get(&oid).filter(|_| seen.insert(oid)) else { return };
            for d in &v.old_deps {
                after(cat, *d, seen, out);
            }
            out.push(v.clone());
        }
        let (mut seen, mut ordered) = (HashSet::new(), Vec::new());
        for v in self.cat.views.values() {
            after(&self.cat, v.oid, &mut seen, &mut ordered);
        }
        for v in ordered {
            let mut n = (*v).clone();
            let what = |cat: &Catalog| Self::named(cat, "view", v.schema, &v.name);
            self.one(v.owner, v.oid, &what, Shape::View(&v), &mut n.query)?;
            for (i, def) in n.defaults.iter_mut().enumerate() {
                if let (Some(def), Some((name, ty))) = (def, v.columns.get(i)) {
                    self.one(v.owner, v.default_oids.get(i).copied().unwrap_or(0), &what, Shape::At(Place::Default(ty, name)), def)?;
                }
            }
            // (By its name a column's collation was the oldest of that name; the query says which.)
            if !self.cat.collations.is_empty()
                && n.collations.iter().any(Option::is_some)
                && let Some(derived) = self.view_collations(&n)
            {
                n.collations = derived;
            }
            if let Some(st) = &v.storage {
                let mut st = self.table(st)?;
                for (c, coll) in st.columns.iter_mut().zip(&n.collations) {
                    c.collation.clone_from(coll);
                }
                n.storage = Some(Arc::new(st));
            }
            self.cat.put_view(n);
        }
        Ok(())
    }

    /// The collations of `v`'s columns, as CREATE VIEW derives them from its query. None: it can't be bound.
    fn view_collations(&self, v: &ViewDef) -> Option<Vec<Option<String>>> {
        let cat = Arc::new(self.cat.clone());
        let ctx = self.ctx.child_over(cat.clone());
        let mut b = Binder::new(&ctx, Vec::new());
        b.cat = cat;
        (b.skip_procs, b.nothing_runs, b.unplanned, b.closed_bodies) = (true, true, true, true);
        let (n, mode) = v.query.look().ok()?.apart();
        let bound = b.with_mode(mode, |b| b.analyze_statement(&n)).0.ok()?;
        let named = bound.cols.iter().zip(&v.columns).map(|(c, (name, ty))| {
            let c = crate::sql::plan::OutCol { name: name.clone(), ..c.clone() };
            b.stored_collation(&c, ty, false).ok()
        });
        named.collect::<Option<Vec<_>>>().filter(|c| c.len() == v.columns.len())
    }

    fn policies(&mut self) -> Result<()> {
        for p in self.cat.policies.values().cloned().collect::<Vec<_>>() {
            let Some(t) = self.cat.tables.get(&p.table).cloned() else { continue };
            let mut n = (*p).clone();
            for (part, def) in n.qual.iter_mut().map(|d| ("USING", d)).chain(n.with_check.iter_mut().map(|d| ("WITH CHECK", d))) {
                let what = |cat: &Catalog| format!("policy {} on {}", super::quote_ident(&p.name), Self::named(cat, "table", t.schema, &t.name));
                self.one(t.owner, p.oid, &what, Shape::At(Place::Policy(&t)), def)?;
                if !def.uses.is_broken() && self.compares_otherwise(&t, &def.sql, true) {
                    let object = what(&self.cat);
                    self.cat.tell(Class::Access, object, "a column it reads had a collation that is there no more, or one of several of its name: it compares as the version before had it", "", "if another one is meant, drop the policy, give the column that collation with ALTER TABLE .. ALTER COLUMN .. TYPE .. COLLATE .., and make the policy again, in one transaction");
                }
                let two = std::mem::take(&mut self.two);
                if let Some(mend) = written_out(&format!("ALTER POLICY {} ON {}.{} {part}", super::quote_ident(&p.name), super::quote_ident(self.cat.schema_name(t.schema)), super::quote_ident(&t.name)), &def.sql, &two)
                    && let Some(item) = self.cat.upgrade_report.last_mut()
                {
                    item.mend = mend;
                }
            }
            self.cat.policies.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    /// The policies `old` over a view or a function that has a date of two meanings: they aren't guessed either.
    fn policies_below(&mut self, old: Vec<u32>) {
        for oid in old {
            let Some(p) = self.cat.policies.get(&oid).cloned() else { continue };
            let Some(t) = self.cat.tables.get(&p.table).cloned() else { continue };
            let mut n = (*p).clone();
            for def in n.qual.iter_mut().chain(&mut n.with_check).filter(|d| !d.uses.is_broken()) {
                let dates = self.by_order_below(&t, def);
                if !dates.is_empty() {
                    let object = format!("policy {} on {}", super::quote_ident(&p.name), Self::named(&self.cat, "table", t.schema, &t.name));
                    self.untold(object, &of_two_meanings(&dates), None, def);
                }
            }
            self.cat.policies.insert(n.oid, Arc::new(n));
        }
    }

    /// Triggers, rules, publications, SQL-standard bodies.
    fn rest(&mut self) -> Result<()> {
        let relation = |cat: &Catalog, oid: u32| {
            (cat.tables.get(&oid).map(|t| (t.clone(), t.owner))).or_else(|| cat.views.get(&oid).map(|v| (v.as_table(), v.owner)))
        };
        for x in self.cat.triggers.values().filter(|x| x.when.is_some()).cloned().collect::<Vec<_>>() {
            let Some((t, owner)) = relation(&self.cat, x.table) else { continue };
            let mut n = (*x).clone();
            if let Some(def) = &mut n.when {
                let what = |cat: &Catalog| format!("trigger {} on {}", super::quote_ident(&x.name), Self::named(cat, "table", t.schema, &t.name));
                let over = self.cat.when_table(&x).unwrap_or_else(|| t.clone());
                self.one(owner, x.oid, &what, Shape::At(Place::When(&over)), def)?;
            }
            self.cat.triggers.insert(n.oid, Arc::new(n));
        }
        for r in self.cat.rules.values().cloned().collect::<Vec<_>>() {
            let Some((t, owner)) = relation(&self.cat, r.table) else { continue };
            let mut n = (*r).clone();
            let what = |cat: &Catalog| format!("rule {} on {}", super::quote_ident(&r.name), Self::named(cat, "table", t.schema, &t.name));
            if let Some(def) = &mut n.qual {
                self.one(owner, r.oid, &what, Shape::Rule(&t, r.event, r.instead, true), def)?;
            }
            for def in &mut n.actions {
                self.one(owner, r.oid, &what, Shape::Rule(&t, r.event, r.instead, false), def)?;
            }
            self.cat.rules.insert(n.oid, Arc::new(n));
        }
        for p in self.cat.publications.values().cloned().collect::<Vec<_>>() {
            let mut n = (*p).clone();
            for r in &mut n.rels {
                if let (Some(def), Some(t)) = (&mut r.qual, self.cat.tables.get(&r.rel).cloned()) {
                    self.one(p.owner, r.oid, &|_| format!("publication {}", super::quote_ident(&p.name)), Shape::At(Place::Predicate(&t)), def)?;
                }
            }
            self.cat.publications.insert(n.oid, Arc::new(n));
        }
        for f in self.cat.functions.values().filter(|f| f.sql_body.is_some()).cloned().collect::<Vec<_>>() {
            let mut def = Def { sql: f.body.to_string(), uses: f.uses.clone() };
            self.one(f.owner, f.oid, &|cat| Self::named(cat, "function", f.schema, &f.name), Shape::Body(&f), &mut def)?;
            // (Its defaults may have come since.)
            let mut n = self.cat.functions.get(&f.oid).map_or_else(|| (*f).clone(), |f| (**f).clone());
            (n.uses, n.body) = (def.uses, def.sql.into());
            self.cat.functions.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    /// What a function whose body this upgrade gave its meaning, or one that calls such a one, gave the sessions that wrote the
    /// rows isn't known: a literal in it may have been another value there, a name another object. So every index computed with
    /// one is built again, and the rows of such partitions and CHECKs are looked at, as where the literal is their own.
    fn computed(&mut self) {
        // (A body that is a string is read anew by each call, as it was: this changed nothing for it, but for what it calls.)
        let settled = settled(&self.cat, &self.otherwise.2);
        let calls = Calls { cat: &self.cat, of: &settled, every: false, results: false };
        // (And what an operator class that isn't built in compares by.)
        let index = |ix: &super::Index| ix.columns.iter().any(|c| calls.compares(c.opclass)) || ix.predicate.iter().chain(ix.columns.iter().filter_map(|c| if let IndexKey::Expr(d) = &c.key { Some(d) } else { None })).any(|d| calls.theirs(d, |_| None));
        let look: Vec<u32> = self.cat.indexes.values().filter(|ix| index(ix)).map(|ix| ix.oid).collect();
        for oid in look {
            self.cat.recollated.entry(oid).or_insert(Doubt::Called);
        }
        doubt_rows(&mut self.cat, &settled, (false, false), &self.virtually);
    }
}

/// Which definitions of `cat` call one of the functions `of`; `every`: all that may compare strings.
struct Calls<'c> {
    cat: &'c Catalog,
    of: &'c HashSet<u32>,
    every: bool,
    /// What the rebuild of the indexes asks too (`Engine::asks_function`): a built-in that didn't take the call's collation, called by its name, as a user's
    /// LANGUAGE internal function or by a user's operator.
    results: bool,
}

impl Calls<'_> {
    fn does(&self, oid: u32) -> bool {
        self.of.contains(&oid) || self.cat.operators.get(&oid).is_some_and(|o| self.of.contains(&o.func))
    }

    /// `column`: the type of what a word names in `d`, a column or VALUE.
    fn theirs<'t>(&self, d: &Def, column: impl Fn(&str) -> Option<&'t DataType>) -> bool {
        // (An operator's or a cast's function as well.)
        self.every && !compares_no_string(d, column)
            || self.results && crate::engine::Engine::asks_function(self.cat, d)
            || d.uses.users().any(|(_, oid)| self.does(oid))
            || d.uses.casts.iter().any(|(source, target, _)| self.cat.casts.values().any(|c| self.of.contains(&c.func) && (c.source, c.target) == (*source, *target)))
    }

    /// Whether operator class `class` compares by one.
    fn compares(&self, class: u32) -> bool {
        self.cat.opclasses.get(&class).is_some_and(|c| self.cat.opmembers.values().any(|m| m.family == c.family && self.does(m.object)))
    }
}

/// Whether no string can be compared in `d`: it is made of columns of plain types, constants of such and what gives such of them alone.
fn compares_no_string<'t>(d: &Def, column: impl Fn(&str) -> Option<&'t DataType>) -> bool {
    if !d.uses.is_made() || d.uses.is_broken() || d.uses.users().next().is_some() {
        return false;
    }
    let Ok(look) = d.look_expr() else { return false };
    let (node, _) = look.apart();
    plain(&node, &|name| {
        use DataType as T;
        column(name).is_some_and(|ty| matches!(ty, T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Float4 | T::Float8 | T::Numeric(..) | T::Date | T::Time(..) | T::Timestamp(..) | T::Timestamptz(..) | T::Interval(..) | T::Uuid))
    })
}

/// `compares_no_string` of an expression; `column`: whether one of the name is of a plain type.
fn plain(n: &Node, column: &dyn Fn(&str) -> bool) -> bool {
    use pg_query::protobuf::{SqlValueFunctionOp, a_const::Val};
    let all = |l: &[Node]| l.iter().all(|n| plain(n, column));
    let one = |n: &Option<Box<Node>>| n.as_deref().is_none_or(|n| plain(n, column));
    match n.node.as_ref() {
        Some(NodeEnum::ColumnRef(c)) => ast::names(&c.fields).last().is_some_and(|name| column(name)),
        // (A string that isn't cast is whatever stands beside it.)
        Some(NodeEnum::AConst(c)) => !matches!(c.val, Some(Val::Sval(_) | Val::Bsval(_))),
        Some(NodeEnum::TypeCast(c)) => {
            const PLAIN: [&str; 14] = ["bool", "int2", "int4", "int8", "float4", "float8", "numeric", "date", "time", "timestamp", "timestamptz", "interval", "uuid", "boolean"];
            let to = c.type_name.as_ref().is_some_and(|t| t.array_bounds.is_empty() && matches!(ast::names(&t.names).iter().map(String::as_str).collect::<Vec<_>>()[..], [n] | ["pg_catalog", n] if PLAIN.contains(&n)));
            to && (matches!(c.arg.as_deref().and_then(|a| a.node.as_ref()), Some(NodeEnum::AConst(_))) || one(&c.arg))
        }
        Some(NodeEnum::AExpr(e)) => one(&e.lexpr) && one(&e.rexpr),
        Some(NodeEnum::BoolExpr(e)) => all(&e.args),
        Some(NodeEnum::NullTest(e)) => one(&e.arg),
        Some(NodeEnum::BooleanTest(e)) => one(&e.arg),
        Some(NodeEnum::CaseExpr(e)) => one(&e.arg) && all(&e.args) && one(&e.defresult),
        Some(NodeEnum::CaseWhen(e)) => one(&e.expr) && one(&e.result),
        Some(NodeEnum::CoalesceExpr(e)) => all(&e.args),
        Some(NodeEnum::MinMaxExpr(e)) => all(&e.args),
        Some(NodeEnum::AArrayExpr(e)) => all(&e.elements),
        Some(NodeEnum::List(l)) => all(&l.items),
        Some(NodeEnum::SqlvalueFunction(f)) => f.op < SqlValueFunctionOp::SvfopCurrentRole as i32,
        Some(NodeEnum::FuncCall(f)) => ast::names(&f.funcname).last().is_some_and(|n| matches!(n.as_str(), "now" | "abs")) && all(&f.args),
        _ => false,
    }
}

/// The rows of what calls one of the functions `of` (`every`: of all that may compare strings) are to be looked at: CHECKs, of domains
/// too, stored generated columns and partition keys (`Engine::validate_again`, `Engine::check_partition_order`). `virtually`: tables
/// whose CHECKs are, whatever they call.
fn doubt_rows(cat: &mut Catalog, of: &HashSet<u32>, (every, results): (bool, bool), virtually: &HashSet<u32>) {
    let calls = Calls { cat, of, every, results };
    let (mut look, mut tables, mut anews, mut domains) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for d in cat.domains.values() {
        let mut n = None;
        for (name, _) in d.checks.iter().filter(|c| !d.invalid.contains(&c.0) && calls.theirs(&c.1, |w| (w == "value").then_some(&d.base))) {
            n.get_or_insert_with(|| (**d).clone()).invalid.push(name.clone());
            look.push(d.con_oids.iter().find(|c| c.0 == *name).map_or(d.oid, |c| c.1));
        }
        domains.extend(n);
    }
    for t in cat.tables.values() {
        let theirs = |d: &Def| calls.theirs(d, |w| t.live_columns().find(|(_, c)| c.name == w).map(|(_, c)| &c.ty));
        let class = |k: &super::partition::PartKeyCol| k.opclass.as_ref().is_some_and(|n| cat.opclasses.values().any(|o| n.ends_with(&o.name) && calls.compares(o.oid)));
        if t.partkey.iter().flat_map(|k| &k.cols).any(|k| class(k) || k.expr.as_ref().is_some_and(&theirs)) {
            look.push(t.oid);
        }
        let anew: Vec<usize> = t.live_columns().filter(|(_, c)| c.generated.as_ref().is_some_and(&theirs)).map(|(i, _)| i).collect();
        anews.extend(anew.iter().map(|i| (t.clone(), *i)));
        let columns = virtually.contains(&t.oid);
        let mut n = None;
        for (i, con) in t.constraints.iter().enumerate().filter(|(_, c)| c.validated) {
            let doubted = match &con.kind {
                ConstraintKind::Check { expr, .. } => columns || theirs(expr) || reads_any(t, &expr.sql, &anew),
                ConstraintKind::NotNull { column } => anew.contains(column),
                _ => false,
            };
            if doubted {
                n.get_or_insert_with(|| (**t).clone()).constraints[i].validated = false;
                look.push(con.oid);
            }
        }
        tables.extend(n);
    }
    for t in tables {
        cat.put_storage(t);
    }
    for d in domains {
        cat.domains.insert(d.oid, Arc::new(d));
    }
    for (t, i) in anews {
        stale(cat, &t, i, Doubt::Called);
    }
    for oid in look {
        cat.recollated.entry(oid).or_insert(Doubt::Called);
    }
}

/// As `cat`, whose definitions are settled already, comes from index key format `from`: the rows of what compares otherwise since are to
/// be looked at, as its indexes are built again. Before format 6 any that compares strings may (a simple CASE), before 8 what calls a function whose
/// result has another collation (`Engine::results_compare_anew`).
pub fn compared_before(cat: &mut Catalog, from: u32) {
    use crate::engine::Engine;
    let results = from < 8 && Engine::results_compare_anew(cat);
    let every = from < 6 && (results || Engine::recollated(cat, from));
    if !every && !results {
        return;
    }
    let of = calling(cat, cat.functions.values().filter(|f| brings(cat, f)).map(|f| f.oid).collect(), Vec::new(), true);
    doubt_rows(cat, &of, (every, results), &HashSet::new());
}

/// Whether function `f` compares something itself, or gives what a domain's collation compares by.
fn brings(cat: &Catalog, f: &Function) -> bool {
    let mut domains = f.ret_domain.iter().chain(f.out_domains.iter().flatten());
    matches!(f.language.as_str(), "sql" | "plpgsql") || f.defaults.iter().any(Option::is_some) || domains.any(|d| cat.typcollation(*d).is_some())
}

/// Generated column `i` of `t` may be computed otherwise by a dump's restore than it is: its rows are tried
/// (`Engine::validate_again`), and so is what its domains check.
fn stale(cat: &mut Catalog, t: &Table, i: usize, doubt: Doubt) {
    let c = &t.columns[i];
    if c.virtual_gen {
        return;
    }
    cat.recollated.entry(c.def_oid).or_insert(doubt);
    let mut at = c.domain;
    while let Some(mut d) = at.and_then(|o| cat.domains.get(&o)).map(|d| (**d).clone()) {
        for (name, _) in d.checks.iter().filter(|c| !c.1.uses.is_broken()) {
            let oid = d.con_oids.iter().find(|c| c.0 == *name).map_or(d.oid, |c| c.1);
            if !d.invalid.contains(name) {
                d.invalid.push(name.clone());
                cat.recollated.entry(oid).or_insert(doubt);
            }
        }
        at = d.parent;
        cat.domains.insert(d.oid, Arc::new(d));
    }
}
