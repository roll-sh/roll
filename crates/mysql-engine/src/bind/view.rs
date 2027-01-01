//! A view in FROM. As the server does, its tables become the query's own where every row of the view is
//! one of theirs: then an index serves a condition on the view, and a row can be changed through it.
//! Otherwise it is a query of its own whose answer is read.

use super::query::{LARGE, LARGEST, conjuncts, renamed};
use super::*;
use crate::catalog::{self, View};
use crate::plan::{Origin, Output};
use crate::planner::{From, Item, Tree};
use crate::walk;
use mysql_parser::ast::{ColumnName, Join, NamedTable, QueryBody, Select, SelectItem, StatementKind};
use mysql_types::Collation;
use std::ops::Range;


/// The highest column of a view that is taken into its reader; and of one whose rows are changed, which can't be a table
/// of its own instead.
const HIGHEST: usize = 512;
const HIGHEST_CHANGED: usize = 1_000;
/// The size of a column that would be too large. A view whose rows are changed can't be a table of its own instead: its
/// other columns are there, and this one is refused to whoever reads it.
const TOO_LARGE: usize = usize::MAX;

/// A view whose tables are among the block's own.
pub(super) struct Merged {
    /// Each column over the block's slots.
    pub exprs: Vec<Expr>,
    /// The nodes of each, or [`TOO_LARGE`].
    sizes: Vec<usize>,
    /// Its tables in the block, and their items in the join.
    pub tables: Range<usize>,
    pub items: Range<usize>,
    /// Its rows can be changed through it.
    pub updatable: bool,
    /// What a row written through it must be: by its own CHECK OPTION and those of the views it is
    /// made of; and when a view above it asks for all there is.
    pub check: Vec<Expr>,
    all: Vec<Expr>,
    pub name: Name,
    /// Its definer's, or the reader's: they say what may be done with what is behind it.
    pub rights: Arc<Rights>,
}

/// `WITH CHECK OPTION`, for a row that is written through a view.
#[derive(Clone)]
#[derive(Default)]
pub struct ViewCheck {
    /// `schema.view`
    pub view: String,
    pub on: Vec<Expr>,
    pub subqueries: Arc<[Subquery]>,
    /// `PARTITION (p0)` instead: where the row has its partition's number, and those it may have.
    pub partitions: Option<(usize, Arc<[u32]>)>,
}

pub(super) fn invalid(n: &Name) -> Error {
    Error::new(1356, format!("View '{}.{}' references invalid table(s) or column(s) or function(s) or definer/invoker of view lack rights to use them", n.schema, n.name))
}

/// The query's one SELECT, when its rows are its tables' rows. ORDER BY and subqueries in the list stand
/// in nobody's way when rows are changed (`changing`).
pub fn mergeable<'q>(algorithm: &str, q: &'q ast::Query, changing: bool) -> Option<&'q Select> {
    let QueryBody::Select(s) = &q.body else { return None };
    let plain = |i: &SelectItem| match i {
        SelectItem::Wildcard { .. } => true,
        SelectItem::Expr { expr, .. } => {
            let made = |e: &ast::Expr| match &e.kind {
                ast::ExprKind::Aggregate(_) | ast::ExprKind::Window(_) | ast::ExprKind::AssignUserVar { .. } => true,
                ast::ExprKind::Subquery(_) | ast::ExprKind::Exists(_) | ast::ExprKind::InQuery { .. } | ast::ExprKind::Quantified { .. } => !changing,
                _ => false,
            };
            !walk::any(expr, &mut |e| made(e))
        }
    };
    let whole = algorithm != "TEMPTABLE" && q.with.is_none() && q.limit.is_none() && q.locking.is_empty() && (changing || q.order_by.is_empty())
        && !s.options.distinct && !s.options.calc_found_rows && !s.from.is_empty() && s.group_by.is_empty() && !s.rollup && s.having.is_none()
        && s.windows.is_empty() && s.items.iter().all(plain);
    whole.then_some(s)
}

/// The tables an expression's subqueries read.
#[derive(Default)]
struct Read(Vec<ast::ObjectName>);

/// A view's columns, and the size of each.
type Parts = (Vec<(Column, Expr)>, Vec<usize>);

impl walk::Names for Read {
    fn column(&mut self, _: &mut ColumnName) {}

    fn table(&mut self, t: &mut NamedTable) {
        self.0.push(t.name.clone());
    }

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}
}

impl Binder<'_> {
    /// A view named in FROM: its place in the join, and the columns `*` has of it.
    pub(super) fn view(&mut self, v: &View, name: Name, alias: String, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        self.settings.grown.view()?;
        let mut tree = vec![];
        let mut room = |n: usize, literals: usize| self.settings.grown.hold(n + literals).map(|h| tree.push(h)).is_ok();
        let parsed = mysql_parser::parse_within(v.query.as_bytes(), &mysql_parser::Mode::default(), &mut room)
            .map_err(|e| if e.code == 1041 { crate::error::from_parser(e) } else { invalid(&name) })?;
        let StatementKind::Query(q) = parsed.statement.kind else { return Err(invalid(&name).into()) };
        // (Within a statement a view is where it was read to.)
        let its = std::ptr::from_ref(v) as usize;
        if self.above.contains(&its) {
            return Err(Error::new(1462, format!("`{}`.`{}` contains view recursion", name.schema, name.name)).into());
        }
        if self.level >= super::query::LEVELS {
            return Err(super::query::too_deep());
        }
        // It sees nothing of the statement that names it, and its strings have the character set it was
        // made with.
        let mut env = None;
        if v.connection != self.settings.env.collation.name() {
            env = Some(Env { collation: Collation::by_name(&v.connection)?, ..self.settings.env.clone() });
        }
        let env = env.as_ref().unwrap_or(self.settings.env);
        let user = if v.invoker { self.settings.user } else { Some(v.definer.as_str()) };
        let free = self.naming == Naming::Free;
        let inner;
        let reader = if free { self.settings.reader } else {
            inner = self.settings.reader.inside(v)?;
            &inner
        };
        let settings = Settings { env, reader, text: (&[], 0), database: Some(&v.schema), locals: None, user, ..self.settings };
        let mut inside = Binder::new(settings, self.relations, &[]);
        inside.views = self.views + 1;
        inside.above = self.above.iter().copied().chain([its]).collect();
        inside.level = self.level + 1;
        inside.naming = if free { Naming::Free } else { Naming::Read };
        (inside.changing, inside.rereads, inside.hands_defaults) = (self.changing, self.rereads, self.hands_defaults);
        inside.shapes = self.shapes.clone();

        // A row can only be changed through one that isn't a table of its own.
        let apart = !self.changing && self.settings.grown.is_apart(its);
        if let Some(s) = mergeable(&v.algorithm, &q, self.changing).filter(|_| !apart) {
            let grown = self.settings.grown.mark();
            inside.copied = Some(0);
            match self.merge(&mut inside, s, v, &name, &alias, items) {
                Ok(true) => {
                    let t = self.block().tables.len() - 1;
                    let star = (0..v.columns.len()).map(|c| (t, c)).collect();
                    let tree = self.block().merged_tree.take().expect("merged just now");
                    return Ok((tree, star));
                }
                Ok(false) => {
                    if !self.changing && (inside.large || inside.varying > 0) {
                        self.settings.grown.stays_apart(its);
                    }
                    // What was bound for it goes, and is counted no more.
                    inside.blocks.clear();
                    inside.shapes = self.shapes.clone();
                    (inside.varying, inside.copied, inside.large) = (0, None, false);
                    self.settings.grown.back(grown);
                }
                Err(e) => return self.absent(e, &name),
            }
        }
        inside.level = self.level;
        let bound = inside.nested(&q);
        if !inside.missing.is_empty() {
            return self.absent(Fail::Missing(inside.missing), &name);
        }
        let q = match bound {
            Ok((q, _)) => q,
            Err(e) => return self.absent(e, &name),
        };
        self.varying += inside.varying;
        self.locks |= inside.locks;
        let names: Vec<Ident> = v.columns.iter().map(|c| Ident { name: c.clone(), span: Default::default() }).collect();
        let q = renamed(q, &names)?;
        self.settings.grown.add(size_of::<Query>() + v.query.len() + q.columns.len() * size_of::<(Output, Expr)>())?;
        let its_name = alias.clone();
        let shown = q.apart || v.algorithm == "TEMPTABLE" || self.is_unmerged(&its_name);
        let columns = self.columns_of(&q, !shown).into_iter().zip(&q.columns).map(|(c, o)| Column { source: Some(through(v, o)), ..c }).collect();
        let slots = self.add(Some(name.schema), alias, columns)?;
        Ok(self.item(items, Item::Derived { slots, query: Arc::new(q), lateral: false, shown }))
    }

    /// Why a view couldn't be bound: what it names isn't loaded yet, or isn't there any more.
    fn absent(&mut self, e: Fail, name: &Name) -> Bound<(Tree, Vec<(usize, usize)>)> {
        match e {
            Fail::Open(ty) => Err(Fail::Open(ty)),
            Fail::Missing(more) => {
                more.into_iter().for_each(|m| if !self.missing.contains(&m) { self.missing.push(m) });
                Ok((Tree::Item(usize::MAX), vec![]))
            }
            // Of a view in it, of what we don't do, of views in circles and of too many it says so itself.
            Fail::Error(e) if matches!(e.code, 1041 | 1116 | 1235 | 1317 | 1345 | 1462 | 1473 | 1927 | 3024) => Err(e.into()),
            Fail::Error(_) => Err(invalid(name).into()),
        }
    }

    /// Bind the view's tables beside the block's own. `false`: it can't be so here, and nothing is
    /// changed.
    fn merge(&mut self, inside: &mut Binder, s: &Select, v: &View, name: &Name, alias: &str, items: &mut Vec<Item>) -> Bound<bool> {
        let first_item = items.len();
        let (changing, optional) = (self.changing, self.optional_side);
        let b = self.block();
        let first_subquery = b.subqueries.len();
        inside.blocks.push(Block { width: b.width, subqueries: std::mem::take(&mut b.subqueries), ..Block::default() });
        let mut from = From { items: std::mem::take(items), ..From::default() };
        let bound = inside.merged_parts(s, v, &mut from);
        let mut made = inside.blocks.pop().expect("pushed above");
        *items = std::mem::take(&mut from.items);
        let b = self.block();
        b.subqueries = std::mem::take(&mut made.subqueries);
        let keep = match &bound {
            _ if inside.large => false,
            Err(_) => false,
            // Where a join may find no row all of the view is NULL, whatever its columns are made of; and
            // what differs each time is computed once for a row.
            Ok((columns, _)) => {
                let slots = columns.iter().all(|c| matches!(c.1.kind, ExprKind::Slot(_)));
                (changing || inside.varying == 0) && !(optional && (!slots || !from.filter.is_empty() || !made.filter.is_empty()))
            }
        };
        if !keep {
            items.truncate(first_item);
            b.subqueries.truncate(first_subquery);
            return if inside.large { Ok(false) } else { bound.map(|_| false) };
        }
        let (columns, sizes) = bound?;

        // The views it is made of, and what they ask of a row.
        let (mut check, mut all) = (Vec::new(), from.filter.clone());
        let mut updatable = made.tables.iter().all(|t| !t.optional);
        for m in made.tables.iter().filter(|t| !t.hidden).filter_map(|t| t.merged.as_ref()) {
            check.extend(m.check.iter().cloned());
            all.extend(m.all.iter().cloned());
            updatable &= m.updatable;
        }
        updatable &= made.tables.iter().filter(|t| !t.hidden).all(|t| t.merged.is_some() || t.columns.iter().all(|c| c.source.as_ref().is_some_and(|s| s.view.is_none())));
        match v.check_option.as_deref() {
            Some("LOCAL") => check.extend(from.filter.iter().cloned()),
            Some(_) => check = all.clone(),
            None => {}
        }
        if changing {
            // A table whose rows decide which of its rows there are isn't changed through the view.
            let mut read = Read::default();
            s.filter.iter().for_each(|f| walk::expr(&mut f.clone(), &mut read));
            let of = |n: &ast::ObjectName, t: &catalog::Table| n.name.name == t.name && n.schema.as_ref().is_none_or(|s| canonical(&s.name) == t.schema);
            let its = |t: &Table| t.columns.first().and_then(|c| c.source.as_ref()).is_some_and(|s| read.0.iter().any(|n| of(n, &s.table)));
            updatable &= !made.tables.iter().any(its);
        }

        let nodes = |e: &Expr| e.nodes();
        self.settings.grown.copies(columns.iter().map(|c| nodes(&c.1)).chain(check.iter().chain(&all).map(nodes)).sum())?;
        let held = self.settings.grown.hold(columns.iter().map(|(c, _)| c.name.len() + size_of::<(Column, Expr)>()).sum())?;
        let b = self.block();
        let first = b.tables.len();
        if b.tables.iter().any(|t| !t.hidden && t.alias == alias && t.schema.as_ref().is_none_or(|s| *s == name.schema)) {
            return Err(Error::new(1066, format!("Not unique table/alias: '{alias}'")).into());
        }
        for mut t in made.tables {
            t.hidden = true;
            if let Some(m) = &mut t.merged {
                m.tables = m.tables.start + first..m.tables.end + first;
            }
            b.tables.push(t);
        }
        b.width = made.width;
        b.filter.append(&mut from.filter);
        b.filter.append(&mut made.filter);
        b.merged_tree = from.tree.take();
        let tables = first..b.tables.len();
        let (columns, exprs) = columns.into_iter().unzip();
        b.tables.push(Table {
            of: None, asks: None, asks_by: None, schema: Some(name.schema.clone()), alias: alias.into(), columns: Columns::new(columns, held), joined: BTreeSet::new(), first_slot: usize::MAX, optional: false, hidden: false,
            merged: Some(Merged { exprs, sizes, tables, items: first_item..items.len(), updatable, check, all, name: name.clone(), rights: inside.settings.reader.rights.clone() }),
        });
        Ok(true)
    }

    /// A column of a block is about to be copied. One of a view may be large: 1041 without room for it. And where a
    /// view that is bound among its reader's tables becomes too large by that, it is bound anew as a table.
    pub(super) fn copies(&mut self, block: usize, table: usize, column: usize) -> Bound<()> {
        let Some(m) = &self.blocks[block].tables[table].merged else { return Ok(()) };
        let nodes = m.sizes[column];
        let all = self.copied.unwrap_or(0).saturating_add(nodes);
        if nodes == TOO_LARGE || self.copied.is_some() && all > LARGE {
            self.large = true;
            return Err(Error::new(1041, "Out of memory; a view's column stands for too large an expression").into());
        }
        self.copied = self.copied.map(|_| all);
        Ok(self.settings.grown.copies(nodes)?)
    }

    /// The view's FROM, WHERE and select list, in a block of its own: its columns, and the size of each.
    fn merged_parts(&mut self, s: &Select, v: &View, from: &mut From) -> Bound<Parts> {
        let star = self.tables_of(&s.from, from)?;
        if let Some(f) = &s.filter {
            let e = self.during("where clause", Phase::Input, |b| b.expr(f))?;
            conjuncts(e, &mut from.filter);
        }
        let list = self.items(&s.items, &star)?;
        if list.len() != v.columns.len() {
            return Err(Error::new(1353, "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts").into());
        }
        let (mut columns, mut sizes) = (Vec::with_capacity(list.len()), Vec::with_capacity(list.len()));
        for (i, name) in list.iter().zip(&v.columns) {
            let before = self.copied;
            let bound = self.during("field list", Phase::Input, |b| b.expr(&i.ast));
            let copied = self.copied.unwrap_or(0) - before.unwrap_or(0);
            // (As large as its own text makes it is well: an index can serve conditions on it only here.)
            // Where rows are changed it can't be a table instead: then it may be as large as all of another's.
            let (most, highest) = if self.changing { (LARGE, HIGHEST_CHANGED) } else { (LARGEST, HIGHEST) };
            let large = self.large || bound.as_ref().is_ok_and(|e| e.height() > highest || copied > most && e.nodes() > most);
            let (e, size) = match (large, self.changing) {
                (false, _) => bound.map(|e| { let n = e.nodes(); (e, n) })?,
                (true, false) => {
                    self.large = true;
                    return Err(Error::new(1041, "Out of memory; a view's column stands for too large an expression").into());
                }
                (true, true) => {
                    (self.large, self.copied) = (false, before);
                    (typing::constant(Value::Null, Type::new(mysql_types::Kind::Null)), TOO_LARGE)
                }
            };
            if self.changing {
                self.copied = before;
            }
            sizes.push(size);
            let mut o = Output { name: name.clone(), ty: e.ty.clone().given_out(), strength: e.strength, nullable: e.nullable, source: None, origin: Origin::Computed, handed: None };
            if let ast::ExprKind::Column(c) = &i.ast.kind {
                o.source = self.source(c);
            }
            if self.hands_defaults.is_some() {
                o.handed = self.handed(&i.ast, false, &o);
            }
            // One that is made of others is nobody's.
            let source = match o.source {
                Some(_) => Some(through(v, &o)),
                None => matches!(e.kind, ExprKind::Stored(..)).then(|| Source::nobodys(&o)),
            };
            let column = Column { source, ..self.column_of(&o, true) };
            columns.push((column, e));
        }
        if !self.missing.is_empty() {
            return Err(Fail::Missing(std::mem::take(&mut self.missing)));
        }
        Ok((columns, sizes))
    }

    /// Whether rows can be changed through a view, for its definition.
    pub fn updatable(&mut self, v: &View) -> Bound<bool> {
        self.naming = Naming::Free;
        self.changing = true;
        self.blocks.push(Block::default());
        let name = Name { schema: v.schema.clone(), name: v.name.clone() };
        let bound = self.view(v, name, v.name.clone(), &mut vec![]);
        let b = self.blocks.pop().expect("pushed above");
        bound?;
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => Ok(b.tables.last().and_then(|t| t.merged.as_ref()).is_some_and(|m| {
                m.updatable && m.exprs.iter().any(|e| matches!(e.kind, ExprKind::Slot(_)))
            })),
            names => Err(Fail::Missing(names)),
        }
    }
}

/// A view's column for the client: of the view by name, and what it is in the table it comes from.
fn through(v: &View, o: &Output) -> Source {
    let view = Some((v.schema.clone(), v.name.clone(), o.name.clone()));
    match &o.source {
        Some(s) => Source { view, ..s.clone() },
        None => {
            let mut c = catalog::Column::plain(0, &o.name, &o.ty);
            c.nullable = o.nullable;
            let table = catalog::Table { schema: v.schema.clone(), name: v.name.clone(), columns: vec![c], ..catalog::Table::NONE };
            Source { alias: v.name.clone(), table: Arc::new(table), column: 0, view }
        }
    }
}

impl Block {
    /// A column as an input row has it.
    pub(super) fn input(&self, t: usize, c: usize) -> Expr {
        let t = &self.tables[t];
        match &t.merged {
            Some(m) => {
                let e = &m.exprs[c];
                Expr { nullable: e.nullable || t.optional, ..e.clone() }
            }
            None => {
                Expr { strength: t.columns[c].strength, ..typing::column(t.first_slot + c, t.columns[c].ty.clone(), t.columns[c].nullable || t.optional) }
            }
        }
    }

    /// The stored table that one of the block's is.
    pub(super) fn stored(&self, t: usize) -> Option<&Arc<crate::catalog::Table>> {
        self.tables[t].columns.first()?.source.as_ref().map(|s| &s.table)
    }

    /// The base table's column that a column is: itself, or what a view's stands for.
    pub(super) fn base(&self, t: usize, c: usize) -> Option<(usize, usize)> {
        let Some(m) = &self.tables[t].merged else { return Some((t, c)) };
        let ExprKind::Slot(slot) = m.exprs[c].kind else { return None };
        let holds = |t: &Table| t.merged.is_none() && (t.first_slot..t.first_slot + t.columns.len()).contains(&slot);
        let at = m.tables.clone().find(|at| holds(&self.tables[*at]))?;
        Some((at, slot - self.tables[at].first_slot))
    }

    /// The relations a merged view names itself, not those of a view in it; for one of its columns only
    /// the one that has it, and which it is there.
    pub(super) fn made_of(&self, m: &Merged, column: Option<usize>) -> Vec<(usize, Option<usize>)> {
        let deeper = |at: usize| m.tables.clone().filter_map(|t| self.tables[t].merged.as_ref()).any(|v| v.tables.contains(&at));
        let its = m.tables.clone().filter(|at| !deeper(*at));
        let Some(c) = column else { return its.map(|at| (at, None)).collect() };
        let slot = &m.exprs[c].kind;
        its.filter_map(|at| {
            let t = &self.tables[at];
            let place = match (&t.merged, slot) {
                (Some(v), _) => v.exprs.iter().position(|e| e.kind == *slot),
                (None, ExprKind::Slot(n)) => n.checked_sub(t.first_slot).filter(|c| *c < t.columns.len()),
                _ => None,
            };
            place.map(|c| (at, Some(c)))
        }).collect()
    }

    /// The base tables of a merged view.
    pub(super) fn bases(&self, m: &Merged) -> Vec<usize> {
        m.tables.clone().filter(|t| self.tables[*t].merged.is_none()).collect()
    }
}

impl Expr {
    /// As a query `up` blocks further in reads it. A subquery's answer is only its own block's.
    pub(super) fn outer(mut self, up: usize) -> Result<Expr, Error> {
        let mut own = false;
        self.change(&mut |e| match e.kind {
            ExprKind::Slot(n) => e.kind = ExprKind::Outer(up, n),
            ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. } => own = true,
            _ => {}
        });
        if own { Err(Error::unsupported("a view's column that is a subquery, inside another subquery")) } else { Ok(self) }
    }
}

/// So that the planner's items of a view are found again by whoever locks them.
pub(super) fn locks(b: &Block, at: usize, i: &Item, n: usize) -> bool {
    match (&b.tables[at].merged, i) {
        (Some(m), _) => m.items.contains(&n),
        (None, Item::Table { first_slot, .. }) => b.tables[at].first_slot == *first_slot,
        _ => false,
    }
}
