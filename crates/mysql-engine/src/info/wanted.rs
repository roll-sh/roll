//! Which schemas and tables a query over information_schema asks for: `WHERE table_schema = 'shop' AND
//! table_name IN ('a', 'b')`. Rows of others needn't be made, and tools ask so all the time.
//!
//! Only what is sure counts: every table of the query is one of information_schema's (a view could read
//! them too), and each time the one asked about is named, its own WHERE has the conditions.

use crate::catalog::same_name;
use crate::walk;
use mysql_parser::ast::{self, BinaryOp, ColumnName, ExprKind as E, Join, Literal, NamedTable, ObjectName, Query, QueryBody, Select, SelectItem, TableRef, TableRefKind};
use mysql_types::{Collation, Type, Value};

/// For each place in the query: the schemas and the tables it may be of. `None` is any.
#[derive(Default)]
pub struct Wanted(Vec<[Option<Vec<String>>; 2]>);

const COLUMNS: [&str; 2] = ["TABLE_SCHEMA", "TABLE_NAME"];

impl Wanted {
    /// `has`: whether the table has a column of that name.
    pub fn of(q: &Query, table: &str, database: Option<&str>, params: &[(Value, Type)], has: impl Fn(&str) -> bool) -> Wanted {
        let mut seen = Named { table, database, times: 0, others: false };
        walk::names(&mut q.clone(), &mut seen);
        let mut found = Finder { table, database, params, has: COLUMNS.map(has), out: Vec::new() };
        if !seen.others {
            found.body(&q.body);
        }
        // One that was met elsewhere may ask for anything.
        if seen.others || found.out.len() != seen.times { Wanted::default() } else { Wanted(found.out) }
    }

    pub fn has(&self, schema: &str, table: &str) -> bool {
        let is = |list: &Option<Vec<String>>, name: &str| list.as_ref().is_none_or(|l| l.iter().any(|n| same(n, name)));
        self.0.is_empty() || self.0.iter().any(|[s, t]| is(s, schema) && is(t, table))
    }

    pub fn has_schema(&self, schema: &str) -> bool {
        self.0.is_empty() || self.0.iter().any(|[s, _]| s.as_ref().is_none_or(|l| l.iter().any(|n| same(n, schema))))
    }
}

/// As these columns compare.
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || Collation::by_name("utf8mb3_general_ci").is_ok_and(|c| c.eq(a.as_bytes(), b.as_bytes()))
}

fn is_own(n: &ObjectName, database: Option<&str>) -> bool {
    n.schema.as_ref().map(|s| &*s.name).or(database).is_some_and(|s| s.eq_ignore_ascii_case("information_schema"))
}

/// Every table a query names, wherever.
struct Named<'a> {
    table: &'a str,
    database: Option<&'a str>,
    times: usize,
    others: bool,
}

impl walk::Names for Named<'_> {
    fn column(&mut self, _: &mut ColumnName) {}

    fn table(&mut self, t: &mut NamedTable) {
        self.whole(&t.name);
    }

    fn items(&mut self, _: &mut Vec<SelectItem>) {}

    fn join(&mut self, _: &mut Join) {}

    fn whole(&mut self, n: &ObjectName) {
        self.others |= !is_own(n, self.database);
        self.times += n.name.name.eq_ignore_ascii_case(self.table) as usize;
    }
}

struct Finder<'a> {
    table: &'a str,
    database: Option<&'a str>,
    params: &'a [(Value, Type)],
    has: [bool; 2],
    out: Vec<[Option<Vec<String>>; 2]>,
}

impl Finder<'_> {
    fn body(&mut self, b: &QueryBody) {
        match b {
            QueryBody::Select(s) => s.from.iter().for_each(|t| self.from(t, s)),
            QueryBody::Nested(q) => crate::walk::deeper(|| self.body(&q.body)),
            QueryBody::SetOperation(s) => std::iter::once(&s.first).chain(s.rest.iter().map(|a| &a.body)).for_each(|b| self.body(b)),
            QueryBody::Values(_) | QueryBody::Table(_) => {}
        }
    }

    fn from(&mut self, t: &TableRef, s: &Select) {
        crate::walk::deeper(|| self.table_here(t, s))
    }

    fn table_here(&mut self, t: &TableRef, s: &Select) {
        match &t.kind {
            TableRefKind::Table(n) if n.name.name.name.eq_ignore_ascii_case(self.table) => {
                let alias = n.alias.as_ref().map_or(&n.name.name.name, |a| &a.name);
                let mut its = [None, None];
                if let Some(f) = &s.filter {
                    self.condition(f, alias, &mut its);
                }
                self.out.push(its);
            }
            TableRefKind::Table(_) | TableRefKind::JsonTable(_) => {}
            TableRefKind::Derived { query, .. } => self.body(&query.body),
            TableRefKind::List(l) => l.iter().for_each(|t| self.from(t, s)),
            TableRefKind::Join(j) => {
                self.from(&j.left, s);
                self.from(&j.right, s);
            }
        }
    }

    /// WHERE takes only rows that meet each of these, whatever joins there are.
    fn condition(&self, e: &ast::Expr, alias: &str, its: &mut [Option<Vec<String>>; 2]) {
        let (column, values) = match &e.kind {
            E::And(l) => return l.iter().for_each(|e| self.condition(e, alias, its)),
            E::Binary { op: BinaryOp::Eq, left, right } => match (&left.kind, &right.kind) {
                (E::Column(c), _) => (c, self.text(right).map(|t| vec![t])),
                (_, E::Column(c)) => (c, self.text(left).map(|t| vec![t])),
                _ => return,
            },
            E::InList { expr, list, not: false } => match &expr.kind {
                E::Column(c) => (c, list.iter().map(|e| self.text(e)).collect()),
                _ => return,
            },
            _ => return,
        };
        let at = COLUMNS.iter().position(|n| same_name(n, &column.name.name)).filter(|at| self.has[*at]);
        let (Some(at), Some(values)) = (at, values) else { return };
        if column.table.as_ref().is_none_or(|t| t.name == *alias) && its[at].is_none() {
            its[at] = Some(values);
        }
    }

    fn text(&self, e: &ast::Expr) -> Option<String> {
        match &e.kind {
            E::Literal(Literal::String { value, charset: None }) => String::from_utf8(value.to_vec()).ok(),
            E::Param(n) => match self.params.get(*n as usize)? {
                (Value::Bytes(b), ty) if ty.is_string() && !ty.is_binary() => Some(ty.charset().decode_lossy(b).into_owned()),
                _ => None,
            },
            E::Func { name, args } if name.schema.is_none() && args.is_empty() && matches!(&*name.name.name.to_ascii_lowercase(), "database" | "schema") => self.database.map(str::to_string),
            _ => None,
        }
    }
}
