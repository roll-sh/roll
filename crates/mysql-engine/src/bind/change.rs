//! Statements that change rows.

use super::*;
use crate::catalog;
use crate::plan::{Lock, Order, Wait};
use crate::planner::{self, From, Item};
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
}

pub enum Source {
    Values(Vec<Vec<Given>>),
    Query(Query),
}

impl Binder<'_> {
    pub fn insert(&mut self, i: &ast::Insert) -> Bound<Insert> {
        let table = self.table_to_change(&i.table)?;
        if !i.partitions.is_empty() {
            return Err(Error::new(1747, "PARTITION () clause on non partitioned table").into());
        }
        let columns = match &i.columns {
            // Without a list: the columns `*` has.
            None => (0..table.columns.len()).filter(|c| !table.columns[*c].invisible).collect(),
            Some(names) => {
                let mut out = Vec::with_capacity(names.len());
                for n in names {
                    let at = self.place(&table, n)?;
                    if out.contains(&at) {
                        return Err(Error::new(1110, format!("Column '{}' specified twice", n.name.name)).into());
                    }
                    out.push(at);
                }
                out
            }
        };
        let width = table.columns.len();
        let beside = beside(i, &table);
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
                let q = self.query(&q)?;
                if q.columns.len() != columns.len() + beside.len() {
                    return Err(wrong_count(1).into());
                }
                Some(q)
            }
            ast::InsertSource::Values(_) => None,
        };
        self.changing = true;
        self.blocks.push(Block { clause: "field list", ..Block::default() });
        let bound = (|| -> Bound<_> {
            let beside: Vec<_> = beside.iter().zip(query.iter().flat_map(|q| &q.columns[columns.len()..]).cloned()).collect();
            // VALUES may name the row's own columns: those given before are what they were given, the
            // others have their defaults.
            self.add_table(&table, table.name.clone(), Some(table.schema.clone()))?;
            self.block().tables[0].optional = true;
            let source = match &i.source {
                ast::InsertSource::Query(_) => Source::Query(query.take().unwrap()),
                ast::InsertSource::Values(rows) => {
                    let mut out = Vec::with_capacity(rows.len());
                    for (n, row) in rows.iter().enumerate() {
                        // `VALUES ()` is a row of defaults.
                        if row.len() != columns.len() && !(row.is_empty() && i.columns.as_ref().is_none_or(Vec::is_empty)) {
                            return Err(wrong_count(n + 1).into());
                        }
                        out.push(row.iter().map(|e| self.given(e)).collect::<Bound<Vec<_>>>()?);
                    }
                    Source::Values(out)
                }
            };
            let mut on_duplicate = Vec::new();
            self.block().tables[0].optional = false;
            if !i.on_duplicate.is_empty() {
                // `VALUES (…) AS new`: the second row by a name of its own.
                let alias = i.row_alias.as_ref().map_or_else(|| NEW_ROW.to_string(), |a| a.name.name.clone());
                self.add_table(&table, alias, None)?;
                let new = self.block().tables.last_mut().unwrap();
                match &i.row_alias {
                    None => new.columns.iter_mut().for_each(|c| c.joined = true),
                    Some(a) if a.columns.is_empty() => {}
                    Some(a) => {
                        if a.columns.len() != columns.len() {
                            return Err(wrong_count(1).into());
                        }
                        let names: Vec<_> = columns.iter().zip(&a.columns).map(|(at, n)| (*at, n.name.clone())).collect();
                        for (at, c) in new.columns.iter_mut().enumerate() {
                            c.name = names.iter().find(|(n, _)| *n == at).map_or(String::new(), |(_, n)| n.clone());
                        }
                    }
                }
                for of in beside.chunk_by(|a, b| from(a.0) == from(b.0)) {
                    let n = of[0].0;
                    let columns = of.iter().map(|(n, o)| Column {
                        name: n.name.name.clone(), ty: o.ty.clone(), nullable: o.nullable, source: o.source.clone(), hidden: true, joined: n.table.is_some(),
                    }).collect();
                    let alias = n.table.as_ref().map_or(BESIDE, |t| &t.name).to_string();
                    self.add(n.schema.as_ref().map(|s| s.name.clone()), alias, columns)?;
                }
                on_duplicate = self.assignments(&table, &i.on_duplicate)?;
            }
            Ok((source, on_duplicate))
        })();
        let b = self.blocks.pop().unwrap();
        let (source, on_duplicate) = bound?;
        debug_assert!(b.width == width || b.width >= 2 * width);
        self.all_found()?;
        if b.subqueries.iter().any(|s| s.query.reads(table.id)) {
            return Err(reads_target(&table).into());
        }
        let reads_row = match &source {
            Source::Values(rows) => !b.lent.is_empty() || rows.iter().flatten().any(|g| matches!(g, Given::Value(e) if !e.slots().is_empty())),
            Source::Query(_) => false,
        };
        Ok(Insert { table, columns, source, reads_row, on_duplicate, subqueries: b.subqueries.into() })
    }

    pub fn update(&mut self, u: &ast::Update) -> Bound<Target> {
        self.changing = true;
        if let Some(w) = &u.with {
            self.common(w)?;
        }
        let mut set = Vec::with_capacity(u.set.len());
        let (query, tables) = self.target(&u.tables, &u.filter, &u.order_by, &u.limit, |b| {
            let mut changed: Vec<usize> = Vec::new();
            for a in &u.set {
                let Some((t, c)) = find(b.blocks.last().unwrap(), &a.column, "field list")? else { return Err(unknown_column(&a.column, "field list").into()) };
                let given = b.during("field list", Phase::Input, |b| b.given(&a.value))?;
                let n = changed.iter().position(|x| *x == t).unwrap_or_else(|| {
                    changed.push(t);
                    changed.len() - 1
                });
                set.push((n, c, given));
            }
            Ok(changed)
        })?;
        Ok(Target { tables, query, set })
    }

    pub fn delete(&mut self, d: &ast::Delete) -> Bound<Target> {
        self.changing = true;
        if let Some(w) = &d.with {
            self.common(w)?;
        }
        let (query, tables) = self.target(&d.from, &d.filter, &d.order_by, &d.limit, |b| {
            if d.targets.is_empty() {
                return Ok(vec![0]);
            }
            let tables = &b.blocks.last().unwrap().tables;
            let mut out = Vec::new();
            for name in &d.targets {
                let its = |t: &Table| t.alias == name.name.name && name.schema.as_ref().is_none_or(|s| t.schema.as_ref() == Some(&s.name));
                match tables.iter().position(its) {
                    Some(t) if !out.contains(&t) => out.push(t),
                    Some(_) => return Err(Error::new(1066, format!("Not unique table/alias: '{}'", name.name.name)).into()),
                    None => return Err(Error::new(1109, format!("Unknown table '{}' in MULTI DELETE", name.name.name)).into()),
                }
            }
            Ok(out)
        })?;
        Ok(Target { tables, query, set: vec![] })
    }

    /// The rows of a join, for the tables of it that `which` names once its FROM is bound.
    fn target(
        &mut self, from: &[ast::TableRef], filter: &Option<ast::Expr>, order: &[ast::OrderItem], limit: &Option<ast::Expr>,
        which: impl FnOnce(&mut Self) -> Bound<Vec<usize>>,
    ) -> Bound<(Query, Vec<Changing>)> {
        self.blocks.push(Block { clause: "where clause", ..Block::default() });
        let bound = (|| -> Bound<_> {
            let mut f = From::default();
            self.from_clause(from, &mut f)?;
            let single = f.items.len() == 1;
            if !single && (!order.is_empty() || limit.is_some()) {
                let what = if order.is_empty() { "LIMIT" } else { "ORDER BY" };
                return Err(Error::new(1221, format!("Incorrect usage of UPDATE and {what}")).into());
            }
            if let Some(e) = filter {
                let e = self.expr(e)?;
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

            self.place_keys(&mut f.items)?;
            let b = self.block();
            let width = b.width;
            let mut tables = Vec::with_capacity(changed.len());
            let mut written = Vec::with_capacity(changed.len());
            for (n, t) in changed.iter().enumerate() {
                let t = &b.tables[*t];
                let place = t.first_slot;
                let of = |i: &&mut Item| matches!(i, Item::Table { first_slot, .. } if *first_slot == place);
                let Some(Item::Table { table, key_slot, lock, .. }) = f.items.iter_mut().find(of) else {
                    return Err(Error::new(1288, format!("The target table {} of the UPDATE is not updatable", t.alias)).into());
                };
                written.push((Name { schema: table.schema.clone(), name: table.name.clone() }, t.alias.clone()));
                let key = *key_slot.get_or_insert(width + n);
                *lock = Some(Lock { exclusive: true, wait: Wait::Yes });
                tables.push(Changing { table: table.clone(), first_slot: place, key_slot: key });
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
            // Whole rows are changed, and SET may read any of the others.
            f.used = (0..width).collect();
            f.limited = limit.is_some();
            f.order = by.iter().map(|o| match o.expr.kind {
                ExprKind::Slot(n) => Some((n, o.desc)),
                _ => None,
            }).collect::<Option<_>>().unwrap_or_default();
            planner::unnest(&mut f, &b.subqueries);
            let planned = planner::join(f);
            if planned.ordered {
                by.clear();
            }
            Ok((planner::sort_and_limit(planned.node, by, limit), tables))
        })();
        let b = self.blocks.pop().unwrap();
        let (root, tables) = bound?;
        self.all_found()?;
        // Only how many there are counts here: each slot is a column.
        let column = Output { name: String::new(), ty: Type::new(mysql_types::Kind::Null), nullable: true, source: None };
        let query = Query { plain: None, root, width: b.width, columns: vec![column; b.width], subqueries: b.subqueries.into() };
        if let Some(t) = tables.iter().find(|t| query.reads_in_subquery(t.table.id)) {
            return Err(reads_target(&t.table).into());
        }
        Ok((query, tables))
    }

    fn assignments(&mut self, table: &catalog::Table, set: &[ast::Assignment]) -> Bound<Vec<(usize, Given)>> {
        set.iter().map(|a| Ok((self.place(table, &a.column)?, self.given(&a.value)?))).collect()
    }

    fn given(&mut self, e: &ast::Expr) -> Bound<Given> {
        Ok(match &e.kind {
            ast::ExprKind::Default(None) => Given::Default,
            _ => Given::Value(self.expr(e)?),
        })
    }

    /// `VALUES(column)`: the row that would have been, in ON DUPLICATE KEY UPDATE.
    pub(super) fn new_row(&mut self, name: &ast::ColumnName) -> Bound<Expr> {
        let b = self.block();
        let found = b.tables.get(1).and_then(|t| t.columns.iter().position(|c| {
            c.source.as_ref().is_some_and(|s| same_name(&s.table.columns[s.column].name, &name.name.name))
        }).map(|c| (t.first_slot + c, t.columns[c].ty.clone())));
        match found {
            Some((slot, ty)) => Ok(typing::column(slot, ty, true)),
            None => Err(unknown_column(name, "field list").into()),
        }
    }

    fn place(&self, table: &catalog::Table, name: &ast::ColumnName) -> Bound<usize> {
        table.columns.iter().position(|c| same_name(&c.name, &name.name.name)).ok_or_else(|| unknown_column(name, "field list").into())
    }

    fn table_to_change(&mut self, name: &ast::ObjectName) -> Bound<Arc<catalog::Table>> {
        let n = self.name(name)?;
        self.may_use(&n, &n.name, true)?;
        match self.relations.get(&n) {
            None => Err(Fail::Missing(vec![n])),
            Some(None) => Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name)).into()),
            Some(Some(r)) => match &**r {
                Relation::Table(t) => Ok(Arc::new(t.clone())),
                Relation::View(_) => Err(Error::unsupported("changing rows through a view").into()),
                Relation::Made(..) => Err(Error::new(1044, format!("Access denied to database '{}'", n.schema)).into()),
            },
        }
    }

    fn all_found(&mut self) -> Bound<()> {
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => Ok(()),
            names => Err(Fail::Missing(names)),
        }
    }
}

/// The alias of the new row when it has none: no name can be written so.
const NEW_ROW: &str = "\0new";
/// And of the columns of `INSERT … SELECT`'s tables that are named alone.
const BESIDE: &str = "\0beside";

/// The columns of the SELECT's own tables that ON DUPLICATE KEY UPDATE names, those of a table
/// together. Groups and distinct rows have none to give.
fn beside(i: &ast::Insert, table: &catalog::Table) -> Vec<ast::ColumnName> {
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
                    Some(t) => t.name == table.name,
                    None => table.columns.iter().any(|c| same_name(&c.name, &n.name.name)),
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
