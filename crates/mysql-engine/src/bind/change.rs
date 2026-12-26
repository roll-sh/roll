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
    /// ON DUPLICATE KEY UPDATE. Slots: the row there is, then the row that would have been.
    pub on_duplicate: Vec<(usize, Given)>,
    pub subqueries: Arc<[Subquery]>,
}

pub enum Source {
    Values(Vec<Vec<Given>>),
    Query(Query),
}

impl Binder<'_> {
    pub fn insert(&mut self, i: &ast::Insert) -> Bound<Insert> {
        let more = if i.replace { Privileges::DELETE } else if !i.on_duplicate.is_empty() { Privileges::UPDATE } else { Privileges::NONE };
        let name = self.name(&i.table)?;
        self.settings.reader.rights.some_of(&name, Privileges::INSERT | more)?;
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
        let its = columns.iter().map(|c| table.columns[*c].name.as_str());
        match i.columns.as_ref().is_some_and(|c| !c.is_empty()) {
            true => its.into_iter().try_for_each(|c| self.settings.reader.rights.column(&name, c, Privileges::INSERT))?,
            false => self.settings.reader.rights.every_column(&name, its, Privileges::INSERT)?,
        }
        let width = table.columns.len();
        let mut query = match &i.source {
            ast::InsertSource::Query(q) => {
                let q = self.query(q)?;
                if q.columns.len() != columns.len() {
                    return Err(wrong_count(1).into());
                }
                Some(q)
            }
            ast::InsertSource::Values(_) => None,
        };
        // VALUES may name the row's own columns (they have their defaults then), which we don't do.
        self.blocks.push(Block { clause: "field list", ..Block::default() });
        let bound = (|| -> Bound<_> {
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
            if !i.on_duplicate.is_empty() {
                let asks = self.asks(&name);
                self.add_table(&table, table.name.clone(), Some(table.schema.clone()))?;
                self.block().tables.last_mut().unwrap().asks = asks;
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
                on_duplicate = self.assignments(&table, &i.on_duplicate)?;
            }
            Ok((source, on_duplicate))
        })();
        let b = self.blocks.pop().unwrap();
        let (source, on_duplicate) = bound?;
        debug_assert!(b.width == 0 || b.width == 2 * width);
        self.all_found()?;
        Ok(Insert { table, columns, source, on_duplicate, subqueries: b.subqueries.into() })
    }

    pub fn update(&mut self, u: &ast::Update) -> Bound<Target> {
        if u.with.is_some() {
            return Err(Error::unsupported("WITH before UPDATE").into());
        }
        let mut set = Vec::with_capacity(u.set.len());
        let (query, tables) = self.target(Privileges::UPDATE, &u.tables, &u.filter, &u.order_by, &u.limit, |b| {
            let mut changed: Vec<usize> = Vec::new();
            for a in &u.set {
                let Some((t, c)) = find(b.blocks.last().unwrap(), &a.column, "field list")? else { return Err(unknown_column(&a.column, "field list").into()) };
                b.may_change(t, Some(c), Privileges::UPDATE)?;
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
        if d.with.is_some() {
            return Err(Error::unsupported("WITH before DELETE").into());
        }
        let (query, tables) = self.target(Privileges::DELETE, &d.from, &d.filter, &d.order_by, &d.limit, |b| {
            if d.targets.is_empty() {
                return Ok(vec![0]);
            }
            let tables = &b.blocks.last().unwrap().tables;
            let mut out = Vec::new();
            for name in &d.targets {
                let its = |t: &Table| t.alias == name.name.name && name.schema.as_ref().is_none_or(|s| t.schema.as_ref() == Some(&s.name));
                match tables.iter().position(its) {
                    Some(t) if !out.contains(&t) => {
                        b.may_change(t, None, Privileges::DELETE)?;
                        out.push(t);
                    }
                    Some(_) => return Err(Error::new(1066, format!("Not unique table/alias: '{}'", name.name.name)).into()),
                    None => return Err(Error::new(1109, format!("Unknown table '{}' in MULTI DELETE", name.name.name)).into()),
                }
            }
            Ok(out)
        })?;
        Ok(Target { tables, query, set: vec![] })
    }

    /// The rows of a join, for the tables of it that `which` names once its FROM is bound.
    ///
    /// `wanted` is asked of a table that is alone; of several each is read, and those to change are
    /// asked about once it is known which they are.
    fn target(
        &mut self, wanted: Privileges, from: &[ast::TableRef], filter: &Option<ast::Expr>, order: &[ast::OrderItem], limit: &Option<ast::Expr>,
        which: impl FnOnce(&mut Self) -> Bound<Vec<usize>>,
    ) -> Bound<(Query, Vec<Changing>)> {
        self.blocks.push(Block { clause: "where clause", ..Block::default() });
        let bound = (|| -> Bound<_> {
            let mut f = From::default();
            if let [ast::TableRef { kind: ast::TableRefKind::Table(_), .. }] = from {
                self.naming = Naming::Change(wanted);
            }
            let named = self.from_clause(from, &mut f);
            self.naming = Naming::Read;
            named?;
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
                (*key_slot, *lock) = (Some(width + n), Some(Lock { exclusive: true, wait: Wait::Yes }));
                tables.push(Changing { table: table.clone(), first_slot: place, key_slot: width + n });
                b.used.extend(place..place + table.columns.len());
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
            f.used = std::mem::take(&mut b.used);
            f.limited = limit.is_some();
            f.order = by.iter().map(|o| match o.expr.kind {
                ExprKind::Slot(n) => Some((n, o.desc)),
                _ => None,
            }).collect::<Option<_>>().unwrap_or_default();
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
        let query = Query { root, width: b.width, columns: vec![column; b.width], subqueries: b.subqueries.into() };
        Ok((query, tables))
    }

    /// ON DUPLICATE KEY UPDATE's.
    fn assignments(&mut self, table: &catalog::Table, set: &[ast::Assignment]) -> Bound<Vec<(usize, Given)>> {
        let name = crate::family::name_of(table);
        set.iter().map(|a| {
            let at = self.place(table, &a.column)?;
            self.settings.reader.rights.column(&name, &table.columns[at].name, Privileges::UPDATE)?;
            Ok((at, self.given(&a.value)?))
        }).collect()
    }

    /// A table of the block that is changed, or one column of it.
    fn may_change(&self, table: usize, column: Option<usize>, wanted: Privileges) -> Bound<()> {
        let t = &self.blocks.last().unwrap().tables[table];
        // What isn't a table of the catalog can't be changed, which is said later.
        let Some(source) = t.columns.first().and_then(|c| c.source.as_ref()) else { return Ok(()) };
        let n = crate::family::name_of(&source.table);
        let rights = &self.settings.reader.rights;
        Ok(match column {
            Some(c) => rights.column(&n, &t.columns[c].name, wanted)?,
            None => rights.on_table(&n, wanted)?,
        })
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

fn wrong_count(row: usize) -> Error {
    Error::new(1136, format!("Column count doesn't match value count at row {row}"))
}
