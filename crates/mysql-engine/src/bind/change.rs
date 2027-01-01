//! Statements that change rows.

use super::*;
use crate::catalog;
use crate::plan::{Lock, Order, Origin, Wait};
use crate::planner::{self, From, Item};
use super::numbering::Writes;
use super::parts::{put_part, put_parts};
use crate::typing;

/// Rows to change. The query answers the whole row of the join, and then the clustered key of each
/// table that is changed: NULL where an outer join found it no row.
pub struct Target {
    pub tables: Vec<Changing>,
    pub query: Query,
    /// UPDATE's assignments in their order: which of `tables`, which of its columns.
    pub set: Vec<(usize, usize, Given)>,
}

pub struct Changing {
    pub table: Arc<catalog::Table>,
    /// Where its columns begin in the row, and where its key is.
    pub first_slot: usize,
    pub key_slot: usize,
    /// Of the joined row, when it is changed through a view.
    pub check: Option<ViewCheck>,
}

/// What a column is given.
#[derive(Clone, Debug)]
pub enum Given {
    Value(Expr),
    /// `DEFAULT`
    Default,
}

pub struct Insert {
    pub table: Arc<catalog::Table>,
    /// The columns given, by place.
    pub columns: Vec<usize>,
    pub source: Source,
    /// Some of VALUES read the row they are of, whose slots are the table's columns.
    pub reads_row: bool,
    /// ON DUPLICATE KEY UPDATE. Slots: the row there is, then the row that would have been, then what
    /// the query answers after `columns`: its tables' columns that are read here.
    pub on_duplicate: Vec<(usize, Given)>,
    pub subqueries: Arc<[Subquery]>,
    /// Of the row, when it goes in through a view.
    pub check: Option<ViewCheck>,
}

/// A row written into the partitions a statement names is to be in one of them.
fn partition_check(t: &catalog::Table, first_slot: usize, only: Arc<[u32]>) -> ViewCheck {
    let column = t.partitioning.as_ref().map(|p| p.column);
    let at = t.columns.iter().position(|c| Some(c.id) == column).expect("a partitioned table has the column");
    ViewCheck { partitions: Some((first_slot + at, only)), ..ViewCheck::default() }
}

/// What an INSERT names.
struct Destination {
    table: Arc<catalog::Table>,
    /// What the statement calls it, and each of the table's columns: `None` for one it can't name.
    alias: String,
    names: Vec<Option<String>>,
    /// The columns of an INSERT that lists none.
    all: Vec<usize>,
    check: Option<ViewCheck>,
    /// It is a view, and what the statement does through it is allowed.
    view: bool,
}

#[allow(clippy::large_enum_variant, reason = "a statement has one")]
pub enum Source {
    Values(Vec<Vec<Given>>),
    Query(Query),
}

/// The slots of a table's JSON columns.
fn documents(i: &Item) -> Vec<usize> {
    let Item::Table { table, first_slot, .. } = i else { return vec![] };
    (*first_slot..).zip(&table.columns).filter(|(_, c)| c.ty.kind == "json").map(|(s, _)| s).collect()
}

impl Binder<'_> {
    pub fn insert(&mut self, i: &ast::Insert) -> Bound<Insert> {
        self.changes = Some(Privileges::INSERT);
        let more = if i.replace { Privileges::DELETE } else if !i.on_duplicate.is_empty() { Privileges::UPDATE } else { Privileges::NONE };
        let name = self.name(&i.table)?;
        self.settings.reader.rights.some_of(&name, Privileges::INSERT | more)?;
        let Destination { table, alias, names, all, check, view } = self.insert_target(i)?;
        let check = match self.chosen(&table, &i.partitions)?.and_then(|c| c.only) {
            Some(only) => Some(partition_check(&table, 0, only)),
            None => check,
        };
        let columns = match &i.columns {
            None => all,
            Some(list) => {
                let mut out = Vec::with_capacity(list.len());
                for n in list {
                    let at = place(&names, n)?;
                    if out.contains(&at) {
                        return Err(Error::new(1110, format!("Column '{}' specified twice", n.name.name)).into());
                    }
                    out.push(at);
                }
                out
            }
        };
        // Through a view more is asked, and was.
        if !view {
            let its = columns.iter().map(|c| table.columns[*c].name.as_str());
            match i.columns.as_ref().is_some_and(|c| !c.is_empty()) {
                true => its.into_iter().try_for_each(|c| self.settings.reader.rights.column(&name, c, Privileges::INSERT))?,
                false => self.settings.reader.rights.every_column(&name, its, Privileges::INSERT)?,
            }
        }
        let width = table.columns.len();
        let beside = beside(i, &alias, &names);
        let mut query = match &i.source {
            ast::InsertSource::Query(q) => {
                let mut q = q.clone();
                if let ast::QueryBody::Select(s) = &mut q.body {
                    s.items.extend(beside.iter().map(|n| ast::SelectItem::Expr {
                        expr: ast::Expr { kind: ast::ExprKind::Column(n.clone()), span: n.name.span },
                        alias: None,
                        name: n.name.name.clone(),
                    }));
                }
                // Into whatever column a number goes, it goes as it was calculated, not rounded to what the query would show: a quotient has
                // more digits than that.
                let at_once = matches!(q.body, ast::QueryBody::Select(_));
                if at_once || matches!(q.body, ast::QueryBody::SetOperation(_)) {
                    self.goes_into = GoesInto { types: columns.iter().map(|c| table.columns[*c].ty.to_type()).collect::<Result<_, _>>()?, at_once };
                }
                self.through = at_once;
                let q = self.query(&q);
                (self.goes_into, self.through) = (GoesInto::default(), false);
                let mut q = q?;
                if q.counts.is_some() {
                    return Err(Error::unsupported("SQL_CALC_FOUND_ROWS in INSERT ... SELECT").into());
                }
                if q.columns.len() != columns.len() + beside.len() {
                    return Err(wrong_count(1).into());
                }
                let kept = matches!(&i.source, ast::InsertSource::Query(q) if matches!(&q.body, ast::QueryBody::Select(s) if s.options.buffer_result));
                q.goes_into_columns(columns.len(), kept || q.root.reads(table.id) && !q.root.is_one_row());
                Some(q)
            }
            ast::InsertSource::Values(_) | ast::InsertSource::Listed { .. } => None,
        };
        self.rereads = true;
        self.blocks.push(Block { clause: "field list", ..Block::default() });
        let bound = (|| -> Bound<_> {
            let beside: Vec<_> = beside.iter().zip(query.iter().flat_map(|q| &q.columns[columns.len()..]).cloned()).collect();
            // VALUES may name the row's own columns: those given before are what they were given, the
            // others have their defaults.
            self.add_table(&table, alias, Some(table.schema.clone()))?;
            let asks = self.asks(&name).then_some(name.clone());
            let row = &mut self.block().tables[0];
            row.named_as(&names);
            (row.optional, row.asks) = (true, asks);
            let source = match &i.source {
                ast::InsertSource::Query(_) => Source::Query(query.take().unwrap()),
                ast::InsertSource::Values(rows) => {
                    let mut out = Vec::with_capacity(rows.len());
                    // What a parameter is by its column, and the digits of a number that is calculated; most statements have neither.
                    let calculates = rows.iter().flatten().any(|e| !matches!(e.kind, ast::ExprKind::Literal(_) | ast::ExprKind::Default(_)));
                    let types: Vec<Type> = if self.has_params || calculates { columns.iter().map(|c| table.columns[*c].ty.to_type()).collect::<Result<_, _>>()? } else { vec![] };
                    for (n, row) in rows.iter().enumerate() {
                        // `VALUES ()` is a row of defaults.
                        if row.len() != columns.len() && !(row.is_empty() && i.columns.as_ref().is_none_or(Vec::is_empty)) {
                            return Err(wrong_count(self.rows_before + n + 1).into());
                        }
                        out.push(row.iter().enumerate().map(|(n, e)| self.given(e, types.get(n))).collect::<Bound<Vec<_>>>()?);
                    }
                    Source::Values(out)
                }
                // Whoever runs it binds them, some at a time ([`crate::listed`]); EXPLAIN says nothing of them.
                ast::InsertSource::Listed { .. } => Source::Values(vec![]),
            };
            let mut on_duplicate = Vec::new();
            self.block().tables[0].optional = false;
            if !i.on_duplicate.is_empty() {
                // `VALUES (…) AS new`: the second row by a name of its own.
                let alias = i.row_alias.as_ref().map_or_else(|| NEW_ROW.to_string(), |a| a.name.name.clone());
                self.add_table(&table, alias, None)?;
                let (asks, called) = (self.block().tables[0].asks.clone(), self.block().tables[0].columns.clone());
                let new = self.block().tables.last_mut().unwrap();
                new.named_as(&names);
                (new.asks, new.asks_by) = (asks, Some(called));
                match &i.row_alias {
                    None => new.joined = (0..new.columns.len()).collect(),
                    Some(a) if a.columns.is_empty() => {}
                    Some(a) => {
                        if a.columns.len() != columns.len() {
                            return Err(wrong_count(1).into());
                        }
                        let names: Vec<_> = columns.iter().zip(&a.columns).map(|(at, n)| (*at, n.name.clone())).collect();
                        let mut list = new.columns.list.clone();
                        for (at, c) in list.iter_mut().enumerate() {
                            c.name = names.iter().find(|(n, _)| *n == at).map_or(String::new(), |(_, n)| n.clone());
                        }
                        new.columns = Columns::new(list, Default::default());
                    }
                }
                for of in beside.chunk_by(|a, b| from(a.0) == from(b.0)) {
                    let n = of[0].0;
                    let columns = of.iter().map(|(n, o)| Column {
                        name: n.name.name.clone(), ty: o.ty.clone(), strength: o.strength, nullable: o.nullable, source: o.source.clone(), hidden: true, handed: None,
                    }).collect();
                    let alias = n.table.as_ref().map_or(BESIDE, |t| &t.name).to_string();
                    self.add(n.schema.as_ref().map(|s| s.name.clone()), alias, columns)?;
                    let table = self.block().tables.last_mut().unwrap();
                    table.joined = of.iter().enumerate().filter(|(_, (n, _))| n.table.is_some()).map(|(at, _)| at).collect();
                }
                for a in &i.on_duplicate {
                    let at = place(&names, &a.column)?;
                    if !view {
                        self.settings.reader.rights.column(&name, &table.columns[at].name, Privileges::UPDATE)?;
                    }
                    let ty = table.columns[at].ty.to_type()?;
                    on_duplicate.push((at, self.given(&a.value, Some(&ty))?));
                }
            }
            Ok((source, on_duplicate))
        })();
        let b = self.blocks.pop().unwrap();
        let (source, on_duplicate) = bound?;
        debug_assert!(b.width == width || b.width >= 2 * width);
        self.all_found()?;
        // (By another name it may be read: `(SELECT MAX(id) FROM t AS x)`.)
        if self.reread.iter().any(|(id, alias)| *id == table.id && *alias == table.name) {
            return Err(reads_target(&table).into());
        }
        let reads_row = match &source {
            Source::Values(rows) => !b.lent.is_empty() || rows.iter().flatten().any(|g| matches!(g, Given::Value(e) if !e.slots().is_empty())),
            Source::Query(_) => false,
        };
        crate::plan::is_storable(self.unsure(Writes::Insert(i), &[table.id], false).as_deref())?;
        Ok(Insert { table, columns, source, reads_row, on_duplicate, subqueries: b.subqueries.into(), check })
    }

    pub fn update(&mut self, u: &ast::Update) -> Bound<Target> {
        (self.changes, self.row_by_row) = (Some(Privileges::UPDATE), !u.order_by.is_empty() || u.limit.is_some());
        self.rereads = true;
        if let Some(w) = &u.with {
            self.common(w, None)?;
        }
        let mut set = Vec::with_capacity(u.set.len());
        let (query, tables) = self.target(Privileges::UPDATE, &u.tables, &u.filter, &u.order_by, &u.limit, |b| {
            let mut changed: Vec<Changed> = Vec::new();
            for a in &u.set {
                let Some((t, c)) = find(b.blocks.last().unwrap(), &a.column, "field list")? else { return Err(unknown_column(&a.column, "field list").into()) };
                b.may_change(b.blocks.last().unwrap(), t, Some(c), Privileges::UPDATE, &b.settings.reader.rights)?;
                let ty = b.blocks.last().unwrap().tables[t].columns[c].ty.clone();
                let given = b.during("field list", Phase::Input, |b| b.given(&a.value, Some(&ty)))?;
                let block = b.blocks.last().unwrap();
                let view = block.tables[t].merged.as_ref().map(|_| t);
                if let Some(m) = block.tables[t].merged.as_ref().filter(|m| !m.updatable) {
                    return Err(not_updatable(&m.name.name, "UPDATE").into());
                }
                let Some((base, c)) = block.base(t, c) else {
                    return Err(Error::new(1348, format!("Column '{}' is not updatable", a.column.name.name)).into());
                };
                if let Some(m) = block.tables[t].merged.as_ref().filter(|_| changed.iter().any(|x| x.view == view && x.table != base)) {
                    return Err(Error::new(1393, format!("Can not modify more than one base table through a join view '{}.{}'", m.name.schema, m.name.name)).into());
                }
                let n = changed.iter().position(|x| x.table == base).unwrap_or_else(|| {
                    changed.push(Changed { table: base, view });
                    changed.len() - 1
                });
                set.push((n, c, given));
            }
            // A row that moves by one name of its table can't be found by the other.
            let block = b.blocks.last().unwrap();
            for (n, x) in changed.iter().enumerate() {
                for (m, y) in changed.iter().enumerate().skip(n + 1) {
                    let (Some(t), Some(u)) = (block.stored(x.table), block.stored(y.table)) else { continue };
                    let moves = |(side, at, _): &(usize, usize, Given)| (*side == n || *side == m) && keeps_place(t, *at);
                    if t.id == u.id && set.iter().any(moves) {
                        let (first, second) = if x.table < y.table { (x, y) } else { (y, x) };
                        let name = |c: &Changed| block.tables[c.table].alias.clone();
                        return Err(Error::new(1706, format!("Primary key/partition key update is not allowed since the table is updated both as '{}' and '{}'.", name(first), name(second))).into());
                    }
                }
            }
            Ok(changed)
        })?;
        self.changes_no_view("UPDATE")?;
        crate::plan::is_storable(self.unsure(Writes::Update(u), &tables.iter().map(|t| t.table.id).collect::<Vec<_>>(), query.width == tables[0].table.columns.len() + 1).as_deref())?;
        Ok(Target { tables, query, set })
    }

    /// With `:=` in a statement the server makes a table of a view, and that one can't be changed.
    fn changes_no_view(&self, verb: &str) -> Bound<()> {
        match &self.through_view {
            Some(name) if self.assigns => Err(not_updatable(name, verb).into()),
            _ => Ok(()),
        }
    }

    pub fn delete(&mut self, d: &ast::Delete) -> Bound<Target> {
        (self.changes, self.row_by_row) = (Some(Privileges::DELETE), !d.order_by.is_empty() || d.limit.is_some());
        self.rereads = true;
        if let Some(w) = &d.with {
            self.common(w, None)?;
        }
        let (query, tables) = self.target(Privileges::DELETE, &d.from, &d.filter, &d.order_by, &d.limit, |b| {
            let block = b.blocks.last().unwrap();
            let mut named = Vec::new();
            if d.targets.is_empty() {
                named.extend(block.tables.iter().position(|t| !t.hidden));
            }
            for name in &d.targets {
                let its = |t: &Table| !t.hidden && t.alias == name.name.name && name.schema.as_ref().is_none_or(|s| t.schema.as_deref() == Some(canonical(&s.name)));
                match block.tables.iter().position(its) {
                    Some(t) if !named.contains(&t) => named.push(t),
                    Some(_) => return Err(Error::new(1066, format!("Not unique table/alias: '{}'", name.name.name)).into()),
                    None => return Err(Error::new(1109, format!("Unknown table '{}' in MULTI DELETE", name.name.name)).into()),
                }
            }
            let mut out = Vec::with_capacity(named.len());
            for t in named {
                b.may_change(block, t, None, Privileges::DELETE, &b.settings.reader.rights)?;
                out.push(match &block.tables[t].merged {
                    None => Changed { table: t, view: None },
                    Some(m) if !m.updatable => return Err(not_updatable(&m.name.name, "DELETE").into()),
                    Some(m) => match block.bases(m)[..] {
                        [base] => Changed { table: base, view: Some(t) },
                        _ => return Err(Error::new(1395, format!("Can not delete from join view '{}.{}'", m.name.schema, m.name.name)).into()),
                    },
                });
            }
            Ok(out)
        })?;
        self.changes_no_view("DELETE")?;
        crate::plan::is_storable(self.unsure(Writes::Delete(d), &tables.iter().map(|t| t.table.id).collect::<Vec<_>>(), false).as_deref())?;
        Ok(Target { tables, query, set: vec![] })
    }

    /// The rows of a join, for the tables of it that `which` names once its FROM is bound.
    ///
    /// `wanted` is asked of a table that is alone; of several each is read, and those to change are
    /// asked about once it is known which they are.
    fn target(
        &mut self, wanted: Privileges, from: &[ast::TableRef], filter: &Option<ast::Expr>, order: &[ast::OrderItem], limit: &Option<ast::Expr>,
        which: impl FnOnce(&mut Self) -> Bound<Vec<Changed>>,
    ) -> Bound<(Query, Vec<Changing>)> {
        self.blocks.push(Block { clause: "where clause", ..Block::default() });
        let mut through_view = None;
        let bound = (|| -> Bound<_> {
            let mut f = From::default();
            if let [ast::TableRef { kind: ast::TableRefKind::Table(_), .. }] = from {
                self.naming = Naming::Change(wanted);
            }
            self.changing = true;
            let bound = self.tables_of(from, &mut f);
            (self.changing, self.naming) = (false, Naming::Read);
            bound?;
            f.filter.append(&mut self.block().filter);
            let single = f.items.len() == 1;
            if !single && (!order.is_empty() || limit.is_some()) {
                let what = if order.is_empty() { "LIMIT" } else { "ORDER BY" };
                return Err(Error::new(1221, format!("Incorrect usage of UPDATE and {what}")).into());
            }
            if let Some(e) = filter {
                self.stands = Stands::Itself;
                let e = self.truth(e)?;
                self.types.constants_hold(&e)?;
                query::conjuncts(e, &mut f.filter);
            }
            let changed = which(self)?;
            let mut by = Vec::new();
            for o in order {
                by.push(Order { expr: self.during("order clause", Phase::Input, |b| b.expr(&o.expr))?, desc: o.desc });
            }
            let limit = match limit {
                Some(count) => Some(self.limit(&ast::Limit { offset: None, count: count.clone() })?),
                None => None,
            };

            f.local = matches!(self.settings.env.zone, mysql_types::Zone::Named(_));
            self.place_keys(&mut f.items)?;
            let parts = self.part_values(&f.items)?;
            put_parts(&mut f, &parts, self.types);
            for o in &mut by {
                put_part(&mut o.expr, &parts);
            }
            let b = self.block();
            let width = b.width;
            let mut tables = Vec::with_capacity(changed.len());
            let mut written = Vec::with_capacity(changed.len());
            for (n, c) in changed.iter().enumerate() {
                let t = &b.tables[c.table];
                if let Some(v) = c.view {
                    through_view = Some(b.tables[v].alias.clone());
                }
                let check = c.view.and_then(|v| b.tables[v].merged.as_ref()).filter(|m| !m.check.is_empty())
                    .map(|m| ViewCheck { view: format!("{}.{}", m.name.schema, m.name.name), on: m.check.clone(), subqueries: Arc::from([]), partitions: None });
                let place = t.first_slot;
                let of = |i: &&mut Item| matches!(i, Item::Table { first_slot, .. } if *first_slot == place);
                let Some(Item::Table { table, key_slot, lock, partitions, .. }) = f.items.iter_mut().find(of) else {
                    return Err(not_updatable(&t.alias, &wanted.text()).into());
                };
                let only = partitions.as_ref().and_then(|p| p.only.clone());
                let check = only.map(|o| partition_check(table, place, o)).or(check);
                // A view's tables were locked with it, by their own names.
                let alias = if c.view.is_some() { &table.name } else { &t.alias };
                written.push((Name { schema: table.schema.clone(), name: table.name.clone() }, alias.clone()));
                let key = *key_slot.get_or_insert(width + n);
                *lock = Some(Lock { exclusive: true, wait: Wait::Yes });
                tables.push(Changing { table: table.clone(), first_slot: place, key_slot: key, check });
            }
            // The others of the join stay as they are read, at every level.
            for i in &mut f.items {
                if let Item::Table { lock, .. } = i {
                    lock.get_or_insert(Lock { exclusive: false, wait: Wait::Yes });
                }
            }
            for (name, alias) in &written {
                self.may_use(name, alias, true)?;
            }
            let b = self.block();
            // Rows the change depends on stay as they are until it is stored.
            for i in &mut f.items {
                if let Item::Table { lock: lock @ None, .. } = i {
                    *lock = Some(Lock { exclusive: false, wait: Wait::Yes });
                }
            }
            b.width += tables.len();
            f.width = b.width;
            f.limit = limit.as_ref().map(query::wanted);
            f.order = by.iter().map(|o| match o.expr.kind {
                ExprKind::Slot(n) => Some((n, o.desc)),
                _ => None,
            }).collect::<Option<_>>().unwrap_or_default();
            // (With an ORDER BY or a LIMIT it all is asked anew for each row, and nothing is put anywhere before.)
            if by.is_empty() && limit.is_none() {
                crate::digits::keep_constants(&mut f, &mut [], &mut b.subqueries, false);
            }
            planner::unnest(&mut f, &b.subqueries);
            // (Its rows have place for the subqueries' values too.)
            b.width = f.width;
            // Whole rows are changed, and SET may read any of the others. One that goes doesn't need its documents, unless
            // the statement asks for them: they are in no index and refer to nothing, and where one is damaged its row can
            // still be deleted.
            let documents: BTreeSet<usize> = if wanted == Privileges::DELETE { f.items.iter().flat_map(documents).collect() } else { BTreeSet::new() };
            f.used = (0..width).filter(|s| !documents.contains(s)).chain(b.lent.iter().copied()).collect();
            let asked: Vec<usize> = f.conditions().into_iter().chain(by.iter().map(|o| &o.expr)).flat_map(|e| e.slots()).collect();
            f.used.extend(asked);
            self.may_look(&mut f);
            f.exact = true;
            let planned = planner::join(f);
            if planned.ordered {
                by.clear();
            }
            Ok((planner::sort_and_limit(planned.node, by, limit), tables))
        })();
        let b = self.blocks.pop().unwrap();
        let (root, mut tables) = bound?;
        self.through_view = through_view;
        self.all_found()?;
        // Only how many there are counts here: each slot is a column.
        let column = Output { name: String::new(), ty: Type::new(mysql_types::Kind::Null), strength: mysql_types::Coercibility::Ignorable, nullable: true, source: None, origin: Origin::Computed, handed: None };
        let mut root = root;
        if self.assigns {
            root.row_by_row(&|name| self.given_vars.contains_key(name));
        }
        let query = Query::new(root, b.width, vec![column; b.width], b.subqueries.into());
        if let Some(t) = tables.iter().find(|t| self.reread.iter().any(|(id, _)| *id == t.table.id)) {
            return Err(reads_target(&t.table).into());
        }
        tables.iter_mut().filter_map(|t| t.check.as_mut()).for_each(|c| c.subqueries = query.subqueries.clone());
        Ok((query, tables))
    }

    /// Whether a relation of a block may be changed, or one of its columns: by `rights`, and what is
    /// behind a view by the view's definer.
    fn may_change(&self, b: &Block, t: usize, column: Option<usize>, wanted: Privileges, rights: &Rights) -> Bound<()> {
        let t = &b.tables[t];
        // What isn't of the catalog can't be changed, which is said later.
        let Some(n) = &t.of else { return Ok(()) };
        match column {
            Some(c) => rights.column(n, &t.columns[c].name, wanted)?,
            None => rights.on_table(n, wanted)?,
        }
        let Some(m) = &t.merged else { return Ok(()) };
        for (at, c) in b.made_of(m, column) {
            self.may_change(b, at, c, wanted, &m.rights).map_err(|_| view::invalid(n))?;
        }
        Ok(())
    }

    fn given(&mut self, e: &ast::Expr, to: Option<&Type>) -> Bound<Given> {
        Ok(match &e.kind {
            ast::ExprKind::Default(None) => Given::Default,
            _ => Given::Value(match to {
                Some(ty) => self.assigned(e, ty)?,
                None => {
                    let mut e = self.expr(e)?;
                    typing::from_where(&mut e);
                    e
                }
            }),
        })
    }

    /// `VALUES(column)`: the row that would have been, in ON DUPLICATE KEY UPDATE.
    pub(super) fn new_row(&mut self, name: &ast::ColumnName) -> Bound<Expr> {
        // Whatever the new row's alias calls it: the table's name for it.
        let b = self.blocks.last().expect("the statement's");
        let its = |t: &Table| t.columns.iter().position(|c| same_name(&c.name, &name.name.name));
        let found = b.tables.get(1).and_then(|t| its(&b.tables[0]).map(|c| (t.first_slot + c, t.columns[c].ty.clone(), c)));
        match found {
            Some((slot, ty, c)) => {
                self.may_read(&b.tables[1], c)?;
                Ok(typing::column(slot, ty, true))
            }
            None => Err(unknown_column(name, "field list").into()),
        }
    }

    /// The table an INSERT writes, by its own name or a view's.
    fn insert_target(&mut self, i: &ast::Insert) -> Bound<Destination> {
        let n = self.name(&i.table)?;
        // (Of a view it is the table behind it that has to be locked to be written.)
        let called = self.called(&n);
        self.may_use(&n, &n.name, matches!(self.relations.get(&called), Some(Some(r)) if matches!(&**r, Relation::Table(_))))?;
        let table = match self.relations.get(&called) {
            None => return Err(Fail::Missing(vec![called])),
            Some(None) => return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name)).into()),
            Some(Some(r)) => match &**r {
                Relation::Table(t) => t.clone(),
                Relation::View(v) => return self.insert_through(i, v, n),
                Relation::Made(..) => return Err(Error::new(1044, format!("Access denied to database '{}'", n.schema)).into()),
            },
        };
        let all = (0..table.columns.len()).filter(|c| !table.columns[*c].invisible).collect();
        let names = table.columns.iter().map(|c| Some(c.name.clone())).collect();
        Ok(Destination { alias: table.name.clone(), table, names, all, check: None, view: false })
    }

    fn insert_through(&mut self, i: &ast::Insert, v: &catalog::View, name: Name) -> Bound<Destination> {
        self.changing = true;
        self.blocks.push(Block::default());
        let bound = self.view(v, name.clone(), name.name.clone(), &mut vec![]);
        let mut b = self.blocks.pop().unwrap();
        self.changing = false;
        bound?;
        self.all_found()?;
        if let Some(t) = b.tables.last_mut() {
            t.of = Some(name.clone());
        }
        let closed = || Error::new(1471, format!("The target table {} of the INSERT is not insertable-into", name.name));
        let at = b.tables.len().checked_sub(1).ok_or_else(closed)?;
        let bases: Vec<Option<(usize, usize)>> = (0..b.tables[at].columns.len()).map(|c| b.base(at, c)).collect();
        let subqueries: Arc<[Subquery]> = std::mem::take(&mut b.subqueries).into();
        let m = b.tables[at].merged.as_ref().filter(|m| m.updatable).ok_or_else(closed)?;
        let its = |n: &ast::ColumnName| b.tables[at].columns.iter().position(|c| same_name(&c.name, &n.name.name)).ok_or_else(|| unknown_column(n, "field list"));
        let full = format!("{}.{}", name.schema, name.name);

        let rights = &self.settings.reader.rights;
        let given = match i.columns.as_ref().filter(|c| !c.is_empty()) {
            Some(list) => list.iter().map(its).collect::<Result<Vec<_>, _>>()?,
            None => (0..bases.len()).collect(),
        };
        given.into_iter().try_for_each(|c| self.may_change(&b, at, Some(c), Privileges::INSERT, rights))?;
        if i.replace {
            self.may_change(&b, at, None, Privileges::DELETE, rights)?;
        }
        for a in &i.on_duplicate {
            self.may_change(&b, at, Some(its(&a.column)?), Privileges::UPDATE, rights)?;
        }
        // The one table that every column given is of.
        let mut target = None;
        for n in i.columns.iter().flatten() {
            let Some((t, _)) = bases[its(n)?] else { return Err(Error::new(1348, format!("Column '{}' is not updatable", n.name.name)).into()) };
            if target.replace(t).is_some_and(|before| before != t) {
                return Err(Error::new(1393, format!("Can not modify more than one base table through a join view '{full}'")).into());
            }
        }
        // Each of the view's columns is one of a table's, and no two are the same.
        if (0..bases.len()).any(|n| bases[n].is_none() || bases[..n].contains(&bases[n])) {
            return Err(closed().into());
        }
        let all = b.bases(m);
        let t = match (target, &all[..]) {
            (Some(t), _) => t,
            (None, [one]) => *one,
            _ => return Err(Error::new(1394, format!("Can not insert into join view '{full}' without fields list")).into()),
        };
        let base = &b.tables[t];
        let table = base.columns.first().and_then(|c| c.source.as_ref()).map(|s| s.table.clone()).ok_or_else(closed)?;
        self.may_use(&Name { schema: table.schema.clone(), name: table.name.clone() }, &table.name, true)?;
        let mut names = vec![None; table.columns.len()];
        let mut listed = Vec::new();
        for (c, at) in b.tables[at].columns.iter().zip(&bases) {
            if let Some((of, n)) = at.filter(|(of, _)| *of == t) {
                debug_assert_eq!(of, t);
                names[n] = Some(c.name.clone());
                listed.push(n);
            }
        }
        let bare = |(c, n): (&catalog::Column, &Option<String>)| n.is_none() && c.default.is_none() && !c.nullable && !c.auto_increment && c.generated.is_none();
        if self.settings.env.mode.strict && !i.ignore && table.columns.iter().zip(&names).any(bare) {
            return Err(Error::new(1423, format!("Field of view '{full}' underlying table doesn't have a default value")).into());
        }
        let mut check = (!m.check.is_empty()).then(|| ViewCheck { view: full, on: m.check.clone(), subqueries, partitions: None });
        // Through a view of several tables no row passes on a real server either, whatever it holds: there
        // is only this table's part of it.
        if let Some(c) = check.as_mut().filter(|_| all.len() > 1) {
            c.on = vec![typing::constant(Value::Int(0), Type::int(mysql_types::Kind::BigInt, false))];
        }
        // The conditions are over the view's row, and there's only this table's.
        if check.is_some() && all.len() == 1 && base.first_slot != 0 {
            return Err(Error::unsupported("INSERT through this view WITH CHECK OPTION").into());
        }
        Ok(Destination { table, alias: name.name, names, all: listed, check, view: true })
    }

    fn all_found(&mut self) -> Bound<()> {
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => Ok(()),
            names => Err(Fail::Missing(names)),
        }
    }
}

/// A table whose rows a statement changes, in the block; and the view that names it.
struct Changed {
    table: usize,
    view: Option<usize>,
}

/// Where a row is kept depends on the column: it is in the key that keeps the rows, or tells the partition.
fn keeps_place(t: &catalog::Table, column: usize) -> bool {
    let c = &t.columns[column];
    let in_key = t.clustered().kind != catalog::IndexKind::Hidden && t.clustered().parts.iter().any(|p| p.column == c.id);
    in_key || t.partitioning.as_ref().is_some_and(|p| p.columns(&t.as_written()).iter().any(|n| same_name(n, &c.name)))
}

impl Table {
    /// Its columns as the statement calls them: through a view that has others for some, or none.
    fn named_as(&mut self, names: &[Option<String>]) {
        if self.columns.iter().zip(names).all(|(c, n)| n.as_ref() == Some(&c.name)) {
            return;
        }
        let mut list = self.columns.list.clone();
        for (c, n) in list.iter_mut().zip(names) {
            c.name = n.clone().unwrap_or_else(|| "\0".into());
        }
        self.columns = Columns::new(list, Default::default());
    }
}

fn not_updatable(name: &str, verb: &str) -> Error {
    Error::new(1288, format!("The target table {name} of the {verb} is not updatable"))
}

/// The table's column that the statement calls so.
fn place(names: &[Option<String>], name: &ast::ColumnName) -> Bound<usize> {
    names.iter().position(|n| n.as_ref().is_some_and(|n| same_name(n, &name.name.name))).ok_or_else(|| unknown_column(name, "field list").into())
}

/// The alias of the new row when it has none: no name can be written so.
const NEW_ROW: &str = "\0new";
/// And of the columns of `INSERT … SELECT`'s tables that are named alone.
const BESIDE: &str = "\0beside";

/// The columns of the SELECT's own tables that ON DUPLICATE KEY UPDATE names, those of a table
/// together. Groups and distinct rows have none to give.
fn beside(i: &ast::Insert, alias: &str, names: &[Option<String>]) -> Vec<ast::ColumnName> {
    let mut out: Vec<ast::ColumnName> = Vec::new();
    let ast::InsertSource::Query(q) = &i.source else { return out };
    match &q.body {
        ast::QueryBody::Select(s) if s.group_by.is_empty() && !s.options.distinct && !s.from.is_empty() => {}
        _ => return out,
    }
    for a in &i.on_duplicate {
        crate::walk::any(&a.value, &mut |e| {
            if let ast::ExprKind::Column(n) = &e.kind {
                let its_own = match &n.table {
                    Some(t) => t.name == alias,
                    None => names.iter().flatten().any(|c| same_name(c, &n.name.name)),
                };
                if !its_own && !out.iter().any(|o| from(o) == from(n) && same_name(&o.name.name, &n.name.name)) {
                    out.push(n.clone());
                }
            }
            false
        });
    }
    out.sort_by(|a, b| from(a).cmp(&from(b)));
    out
}

fn from(n: &ast::ColumnName) -> (Option<&str>, Option<&str>) {
    (n.schema.as_ref().map(|s| &*s.name), n.table.as_ref().map(|t| &*t.name))
}

fn reads_target(t: &catalog::Table) -> Error {
    Error::new(1093, format!("You can't specify target table '{}' for update in FROM clause", t.name))
}

fn wrong_count(row: usize) -> Error {
    Error::new(1136, format!("Column count doesn't match value count at row {row}"))
}
