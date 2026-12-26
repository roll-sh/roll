//! Statements that change rows.

use super::*;
use crate::catalog;
use crate::plan::{Lock, Order, Wait};
use crate::planner::{self, From, Item, Tree};
use crate::typing;
use mysql_parser::ast::TableRefKind;

/// Rows to change: each is the table's whole row in its columns' order, and then its clustered key.
pub struct Target {
    pub table: Arc<catalog::Table>,
    pub query: Query,
    /// UPDATE's assignments in their order. Their slots are the row's, as it is by then.
    pub set: Vec<(usize, Given)>,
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
                self.add_table(&table, table.name.clone(), Some(table.schema.clone()))?;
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
        self.target(&u.tables, &u.filter, &u.order_by, &u.limit, &u.set, "a multi-table UPDATE")
    }

    pub fn delete(&mut self, d: &ast::Delete) -> Bound<Target> {
        if d.with.is_some() || !d.targets.is_empty() {
            return Err(Error::unsupported("this form of DELETE").into());
        }
        self.target(&d.from, &d.filter, &d.order_by, &d.limit, &[], "a multi-table DELETE")
    }

    fn target(&mut self, from: &[ast::TableRef], filter: &Option<ast::Expr>, order: &[ast::OrderItem], limit: &Option<ast::Expr>, set: &[ast::Assignment], many: &str) -> Bound<Target> {
        let [ast::TableRef { kind: TableRefKind::Table(named), .. }] = from else { return Err(Error::unsupported(many).into()) };
        let table = self.table_to_change(&named.name)?;
        let alias = named.alias.as_ref().map_or(&table.name, |a| &a.name).clone();
        let width = table.columns.len();
        self.blocks.push(Block { clause: "where clause", ..Block::default() });
        let bound = (|| -> Bound<_> {
            self.add_table(&table, alias.clone(), Some(table.schema.clone()))?;
            let mut f = From { width: width + 1, used: (0..width).collect(), limited: limit.is_some(), ..From::default() };
            if let Some(e) = filter {
                f.filter.push(self.expr(e)?);
            }
            let set = self.during("field list", Phase::Input, |b| b.assignments(&table, set))?;
            let mut by = Vec::new();
            for o in order {
                by.push(Order { expr: self.during("order clause", Phase::Input, |b| b.expr(&o.expr))?, desc: o.desc });
            }
            let limit = match limit {
                Some(count) => Some(self.limit(&ast::Limit { offset: None, count: count.clone() })?),
                None => None,
            };
            f.order = by.iter().map(|o| match o.expr.kind {
                ExprKind::Slot(n) => Some((n, o.desc)),
                _ => None,
            }).collect::<Option<_>>().unwrap_or_default();
            f.items.push(Item::Table {
                table: table.clone(), alias, first_slot: 0, hints: named.index_hints.clone(), key_slot: Some(width),
                lock: Some(Lock { exclusive: true, wait: Wait::Yes }),
            });
            f.tree = Some(Tree::Item(0));
            let planned = planner::join(f);
            if planned.ordered {
                by.clear();
            }
            Ok((planner::sort_and_limit(planned.node, by, limit), set))
        })();
        let b = self.blocks.pop().unwrap();
        let (root, set) = bound?;
        self.all_found()?;
        let mut columns: Vec<Output> = b.tables[0].columns.iter().map(|c| Output { name: c.name.clone(), ty: c.ty.clone(), nullable: c.nullable, source: None }).collect();
        columns.push(Output { name: String::new(), ty: Type::varchar(0, mysql_types::Collation::BINARY), nullable: false, source: None });
        Ok(Target { table, query: Query { root, width: width + 1, columns, subqueries: b.subqueries.into() }, set })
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
