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

use super::{Catalog, ConstraintKind, Def, Function, IndexKey, Table, ViewDef};
use crate::error::Result;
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
    /// Its statement or expression as older builds read it (`binder::pin`), or as this one does.
    fn parse(self, sql: &str, old: bool) -> Result<Node> {
        match (self, old) {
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
        Some(Function { body: sql.to_string(), uses, ..f.clone() })
    }

    /// Bind it once, for what is wrong with it.
    fn try_bind(self, b: &mut Binder, sql: &str) -> Result<()> {
        let n = self.parse(sql, true)?;
        match self {
            Shape::At(p) => b.bind_at(p, &n).map(|_| ()),
            Shape::View(_) => b.analyze_statement(&n).map(|_| ()),
            Shape::Rule(t, event, instead, true) => b.check_rule(t, event, Some(&n), &[], instead).map(|_| ()),
            Shape::Rule(t, event, instead, false) => b.check_rule(t, event, None, std::slice::from_ref(&n), instead).map(|_| ()),
            Shape::Body(_) => print::bind_body(b, &self.body(sql, true).expect("a body")),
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
    said: Vec<(String, String)>,
}

/// The definitions of `cat` with what they mean, and what to tell about some: the object, and what.
pub fn upgrade(ctx: &ExecCtx, cat: &Catalog) -> Result<(Catalog, Vec<(String, String)>)> {
    READING.set(true);
    let _reads = Reads;
    let mut u = Upgrade { ctx, cat: cat.clone(), others: HashMap::new(), settings: HashMap::new(), aggregates: HashMap::new(), said: Vec::new() };
    u.cat.recollated = super::old_collations::in_doubt(cat);
    u.cat = super::old_collations::upgrade(u.cat, &mut u.said);
    u.domains()?;
    u.functions()?;
    u.tables()?;
    u.indexes()?;
    u.views()?;
    u.policies()?;
    u.rest()?;
    u.cat.names_format = NAMES_FORMAT;
    u.cat.index_keys_begun |= u.cat.catalog_format == 6;
    u.cat.catalog_format = super::persist::CATALOG_FORMAT;
    Ok((u.cat, u.said))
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
        let f = Rc::new(self.sets(owner, &["timezone", "datestyle", "intervalstyle", "timezone_abbreviations"]).format_ctx());
        self.settings.insert(owner, f.clone());
        f
    }

    /// The aggregates on `owner`'s own search path in this database that are theirs or a superuser's. The builds before
    /// stored a user's function with its schema, but an aggregate by its bare name, and found it by the path of whoever
    /// used the definition (`max` of a citext column was citext's with that on the path, else text's).
    fn aggregates(&mut self, owner: u32) -> Rc<HashSet<u32>> {
        if let Some(a) = self.aggregates.get(&owner) {
            return a.clone();
        }
        let name = self.cat.roles.get(&owner).map_or_else(String::new, |r| r.name.clone());
        let path = self.sets(owner, &["search_path"]).search_path(&name);
        let trusted = |role: u32| role == owner || self.cat.is_superuser(role);
        let there: HashSet<u32> = path.iter().filter_map(|s| Some(self.cat.schema_by_name(s)?.oid)).collect();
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
            f.clock = Clock { now: self.ctx.fmt().clock.now + day * 86_400_000_000 };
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

    /// Bind `sql` with names without a schema looked for in `path`, leaving `hidden` functions and
    /// operators and `casts` out.
    fn read(&self, (owner, under): (u32, &FormatCtx), shape: Shape, sql: &str, path: &[String], (hidden, casts): (&HashSet<u32>, &HashSet<u32>)) -> Result<Decisions> {
        let mut cat = self.cat.clone();
        for c in casts {
            cat.casts.remove(c);
        }
        let cat = Arc::new(cat);
        let base = self.ctx.child_with_path(self.ctx.params, path.to_vec());
        let ctx = base.child_over(cat.clone()).reading_as(under);
        let _hide = super::seal::hide(hidden.clone());
        let mut b = Binder::new(&ctx, Vec::new());
        b.cat = cat.clone();
        crate::sql::binder::note_catalog(&cat);
        (b.skip_procs, b.unplanned, b.closed_bodies) = (true, true, true);
        b.body_here = matches!(shape, Shape::Body(_));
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
        for (ask, oid) in uses.users() {
            let by = match ask {
                Ask::Routine { .. } | Ask::Cast { .. } => self.cat.functions.get(&oid).map(|f| f.owner),
                Ask::Operator { .. } => self.cat.operators.get(&oid).map(|o| o.owner),
                _ => None,
            };
            let Some(by) = by.filter(|by| !trusted(*by)) else { continue };
            let role = self.cat.roles.get(&by).map_or_else(|| by.to_string(), |r| super::quote_ident(&r.name));
            if self.for_these_types(ask, oid).into_iter().any(trusted) {
                return Err(undecided(format!("role {role} has a {} that would be used instead of one the owner or a superuser made for the same types", ask.name())));
            }
            let what = format!("{} of role {role}", ask.name());
            if !said.contains(&what) {
                said.push(what);
            }
        }
        Ok(said)
    }

    /// Whether every user's object found by a name without a schema is the only one of the name, and one
    /// the owner of the definition can be taken to have meant.
    fn decisive(&self, cat: &Catalog, owner: u32, uses: &Decisions, path: &[String]) -> Result<()> {
        if path.is_empty() {
            return Ok(());
        }
        for (ask, oid) in uses.users() {
            let Some(name) = ask.bare() else { continue };
            let schemas = cat.schemas_with(ask, name);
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
        let others = self.others(owner);
        let under = self.settings_of(owner);
        AGGREGATES.set(self.aggregates(owner));
        let later = |oid: &&u32| made != 0 && **oid > made;
        let made_later: HashSet<u32> = (self.cat.functions.values().map(|f| &f.oid)).chain(self.cat.operators.values().map(|o| &o.oid)).filter(later).copied().collect();
        let casts_later: HashSet<u32> = self.cat.casts.values().map(|c| &c.oid).filter(later).copied().collect();
        let early: HashSet<u32> = others.0.union(&made_later).copied().collect();
        let early_casts: HashSet<u32> = others.1.union(&casts_later).copied().collect();
        let everywhere: Vec<String> = self.cat.schemas.values().filter(|s| s.oid >= super::FIRST_USER_OID || s.name == "public").map(|s| s.name.clone()).collect();
        let none = HashSet::new();
        // What the definition has been calling, whoever's it is, but for what was made since; then with that, too.
        // By names without a schema only what its owner or a superuser made.
        let ways: [(&[String], (&HashSet<u32>, &HashSet<u32>)); 4] = [
            (&[], (&made_later, &casts_later)),
            (&[], (&none, &none)),
            (&everywhere, (&early, &early_casts)),
            (&everywhere, (&others.0, &others.1)),
        ];
        let mut why: Option<crate::error::Error> = None;
        let mut found = None;
        for (path, sets) in ways {
            let read = self.read((owner, &under), shape, &d.sql, path, sets).and_then(|uses| Ok((self.of_others(owner, &uses)?, uses)));
            match read {
                Ok(r) => {
                    found = Some(r);
                    break;
                }
                // (Why the last way failed says most, but for objects of others'.)
                Err(e) if why.as_ref().is_none_or(|w| w.code != UNDECIDED) => why = Some(e),
                Err(_) => {}
            }
            // (Not to be made up for by leaving it out.)
            if path.is_empty() && why.as_ref().is_some_and(|w| w.code == UNDECIDED) {
                break;
            }
        }
        let Some((of_others, uses)) = found else {
            let why = why.map_or_else(String::new, |e| e.message.to_string());
            if matches!(shape, Shape::View(_)) && why.contains("specified in USING clause")
                && let Some(sql) = mended(&d.sql)
            {
                d.sql = sql;
                return self.one(owner, made, what, shape, d);
            }
            // (Said with the object when it is used or printed.)
            let object = what(&self.cat);
            self.said.push((object.clone(), format!("can't be bound, and fails when it is used until it is made again: {why}")));
            d.uses = Arc::new(Decisions::broken(format!("{object}: {why}")));
            return Ok(());
        };
        if !of_others.is_empty() {
            self.said.push((what(&self.cat), format!("goes on using {}: make it again if that isn't meant", of_others.join(", "))));
        }
        // (Before format 1 a bare name could be a user's: it is the built-in's from now on.)
        if self.cat.names_format == 0 {
            // (One that takes just these types: any other would have been weighed against the built-in's.)
            let mut users: Vec<String> = uses.builtins().filter(|a| a.bare().is_some() && !self.for_these_types(a, 0).is_empty()).map(Ask::name).collect();
            users.dedup();
            if !users.is_empty() {
                self.said.push((what(&self.cat), format!("is taken to mean the built-in {}, where a user's has the name too: make it again if that isn't meant", users.join(", "))));
            }
        }
        let doubtful = self.doubtful(&uses, &under);
        if !doubtful.is_empty() {
            let by = format!("TimeZone {}, DateStyle order {:?}", under.tz.name(), under.date_style.order);
            self.said.push((what(&self.cat), format!("is taken to mean {}, by its owner's settings here ({by}): make it again if that isn't meant", doubtful.join(", "))));
        }
        d.uses = Arc::new(uses);
        Ok(())
    }

    fn named(cat: &Catalog, kind: &str, schema: u32, name: &str) -> String {
        format!("{kind} {}.{}", super::quote_ident(cat.schema_name(schema)), super::quote_ident(name))
    }

    fn domains(&mut self) -> Result<()> {
        for d in self.cat.domains.values().filter(|d| d.oid >= super::FIRST_USER_OID).cloned().collect::<Vec<_>>() {
            let mut n = (*d).clone();
            let what = |cat: &Catalog| Self::named(cat, "domain", d.schema, &d.name);
            if let Some(def) = &mut n.default {
                self.one(d.owner, d.oid, &what, Shape::At(Place::Default(&d.base, &d.name)), def)?;
            }
            for (name, def) in &mut n.checks {
                let made = d.con_oids.iter().find(|c| c.0 == *name).map_or(d.oid, |c| c.1);
                self.one(d.owner, made, &what, Shape::At(Place::Domain(&d.base)), def)?;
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
                    self.one(f.owner, f.oid, &what, Shape::At(Place::arg(&f, i)), def)?;
                }
            }
            self.cat.functions.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }

    fn table(&mut self, t: &Arc<Table>) -> Result<Table> {
        let mut n = (**t).clone();
        let what = |cat: &Catalog| Self::named(cat, "table", t.schema, &t.name);
        for (i, c) in t.columns.iter().enumerate().filter(|(_, c)| !c.dropped) {
            let to = &mut n.columns[i];
            for def in to.default.iter_mut().chain(&mut to.generated) {
                self.one(t.owner, c.def_oid, &what, Shape::At(Place::column(t, i)), def)?;
            }
        }
        for con in &mut n.constraints {
            match &mut con.kind {
                ConstraintKind::Check { expr, .. } => self.one(t.owner, con.oid, &what, Shape::At(Place::Check(t)), expr)?,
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
        for k in n.partkey.iter_mut().flat_map(|k| &mut k.cols) {
            if let Some(def) = &mut k.expr {
                self.one(t.owner, t.oid, &what, Shape::At(Place::Key(t)), def)?;
            }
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
            for c in &mut n.columns {
                if let IndexKey::Expr(def) = &mut c.key {
                    self.one(t.owner, ix.oid, &what, Shape::At(Place::Key(&t)), def)?;
                }
            }
            if let Some(def) = &mut n.predicate {
                self.one(t.owner, ix.oid, &what, Shape::At(Place::Predicate(&t)), def)?;
            }
            self.cat.put_index(n);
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
        (b.skip_procs, b.unplanned, b.closed_bodies) = (true, true, true);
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
            for def in n.qual.iter_mut().chain(&mut n.with_check) {
                let what = |cat: &Catalog| format!("policy {} on {}", super::quote_ident(&p.name), Self::named(cat, "table", t.schema, &t.name));
                self.one(t.owner, p.oid, &what, Shape::At(Place::Policy(&t)), def)?;
            }
            self.cat.policies.insert(n.oid, Arc::new(n));
        }
        Ok(())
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
                self.one(owner, x.oid, &what, Shape::At(Place::When(&t)), def)?;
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
            let mut def = Def { sql: f.body.clone(), uses: f.uses.clone() };
            self.one(f.owner, f.oid, &|cat| Self::named(cat, "function", f.schema, &f.name), Shape::Body(&f), &mut def)?;
            // (Its defaults may have come since.)
            let mut n = self.cat.functions.get(&f.oid).map_or_else(|| (*f).clone(), |f| (**f).clone());
            n.uses = def.uses;
            self.cat.functions.insert(n.oid, Arc::new(n));
        }
        Ok(())
    }
}
