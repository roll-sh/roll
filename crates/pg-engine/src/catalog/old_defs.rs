//! Definitions stored by older builds, given what their names mean.
//!
//! Until names format 2 a definition was its text alone (`Def::has_table`), bound again whenever it was
//! used: a built-in's name was the built-in one, most users' objects were named with their schemas, but
//! which overload, operator or cast was meant was chosen each time, among whatever there was by then.
//! Opening a database of before binds each once and keeps the choices.
//!
//! It is bound as its owner meant it as far as that can be told. Only objects that the definition's owner
//! or a superuser made are considered where others have the same name: anybody else's would become part of
//! somebody's definition for good. An object made after the definition (its oid is higher; CREATE OR
//! REPLACE keeps one's, so that can't be ruled out) is considered only when the definition doesn't bind
//! without it. A name without a schema that isn't a built-in's (some
//! were stored so) is looked for in every schema, and must be in one only. What isn't decided so is not
//! guessed: the definition is kept, and says what is wrong with it when it is used (`Decisions::broken`).
//! What was decided among several possibilities is reported.

use super::{Catalog, ConstraintKind, Def, Function, IndexKey, Table, ViewDef};
use crate::error::Result;
use crate::exec::ExecCtx;
use crate::sql::binder::decisions::{Ask, Decisions, Mode};
use crate::sql::binder::place::{Place, exclusion_text};
use crate::sql::binder::{Binder, ast};
use crate::sql::ruleutils as print;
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
}

/// Whether older builds' definitions are being read, by their names: nowhere but in `upgrade`.
pub(crate) fn reading() -> bool {
    READING.get()
}

struct Reads;

impl Drop for Reads {
    fn drop(&mut self) {
        READING.set(false);
    }
}

struct Upgrade<'c, 'a> {
    ctx: &'c ExecCtx<'a>,
    cat: Catalog,
    /// Per owner of definitions: the functions and operators, and the casts, not to consider.
    others: HashMap<u32, Rc<(HashSet<u32>, HashSet<u32>)>>,
    said: Vec<(String, String)>,
}

/// The definitions of `cat` with what they mean, and what to tell about some: the object, and what.
pub fn upgrade(ctx: &ExecCtx, cat: &Catalog) -> Result<(Catalog, Vec<(String, String)>)> {
    READING.set(true);
    let _reads = Reads;
    let mut u = Upgrade { ctx, cat: cat.clone(), others: HashMap::new(), said: Vec::new() };
    u.domains()?;
    u.functions()?;
    u.tables()?;
    u.indexes()?;
    u.views()?;
    u.policies()?;
    u.rest()?;
    u.cat.names_format = NAMES_FORMAT;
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

    /// Bind `sql` with names without a schema looked for in `path`, leaving `hidden` functions and
    /// operators and `casts` out.
    fn read(&self, owner: u32, shape: Shape, sql: &str, path: &[String], (hidden, casts): (&HashSet<u32>, &HashSet<u32>)) -> Result<Decisions> {
        let mut cat = self.cat.clone();
        for c in casts {
            cat.casts.remove(c);
        }
        let cat = Arc::new(cat);
        let base = self.ctx.child_with_path(self.ctx.params, path.to_vec());
        let ctx = base.child_over(cat.clone());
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
        self.decisive(&cat, owner, &uses, path)?;
        // It must be all this build asks, too.
        crate::sql::binder::decisions::take_missed();
        shape.every_way(&ctx, &cat, sql, false, uses.stored())?;
        match crate::sql::binder::decisions::take_missed() {
            Some(m) => Err(crate::error::internal(m)),
            None => Ok(uses),
        }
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
        let later = |oid: &&u32| made != 0 && **oid > made;
        let (mut early, mut early_casts) = (*others).clone();
        early.extend(self.cat.functions.values().map(|f| &f.oid).chain(self.cat.operators.values().map(|o| &o.oid)).filter(later));
        early_casts.extend(self.cat.casts.values().map(|c| &c.oid).filter(later));
        let everywhere: Vec<String> = self.cat.schemas.values().filter(|s| s.oid >= super::FIRST_USER_OID || s.name == "public").map(|s| s.name.clone()).collect();
        let none = HashSet::new();
        let mut why: Option<crate::error::Error> = None;
        let mut found = None;
        'ways: for path in [&[][..], &everywhere[..]] {
            for sets in [(&early, &early_casts), (&others.0, &others.1)] {
                match self.read(owner, shape, &d.sql, path, sets) {
                    Ok(r) => {
                        found = Some((r, path));
                        break 'ways;
                    }
                    // (Why the last way failed says most, but for objects of others'.)
                    Err(e) if why.as_ref().is_none_or(|w| w.code != UNDECIDED) => why = Some(e),
                    Err(_) => {}
                }
            }
        }
        let Some((uses, path)) = found else {
            let why = why.map_or_else(String::new, |e| e.message.to_string());
            // (Said with the object when it is used or printed.)
            let object = what(&self.cat);
            self.said.push((object.clone(), format!("can't be bound, and fails when it is used until it is made again: {why}")));
            d.uses = Arc::new(Decisions::broken(format!("{object}: {why}")));
            return Ok(());
        };
        // (Were everything considered, as older builds did, would it have meant something else?)
        if let Ok(all) = self.read(owner, shape, &d.sql, path, (&none, &none))
            && !uses.same_as(&all)
        {
            let names = uses.differing(&all).join(", ");
            self.said.push((what(&self.cat), format!("is taken to mean its owner's or a superuser's objects, or older ones, for {names}, where others match as well: make it again if that isn't meant")));
        }
        // (Before format 1 a bare name could be a user's: it is the built-in's from now on.)
        if self.cat.names_format == 0 {
            let users: Vec<String> = uses.builtins().filter(|a| a.bare().is_some_and(|n| !self.cat.schemas_with(a, n).is_empty())).map(Ask::name).collect();
            if !users.is_empty() {
                self.said.push((what(&self.cat), format!("is taken to mean the built-in {}, where a user's has the name too: make it again if that isn't meant", users.join(", "))));
            }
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
            if let Some(st) = &v.storage {
                n.storage = Some(Arc::new(self.table(st)?));
            }
            self.cat.put_view(n);
        }
        Ok(())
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
