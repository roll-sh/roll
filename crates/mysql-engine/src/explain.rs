//! EXPLAIN: the plan as the server's table shows one, a row for each table that is read; and as a
//! tree, with every step.

use crate::api::Sink;
use crate::catalog::IndexKind;
use crate::plan::{Access, Join, Node, Op, Query, Scan};
use crate::session::Session;
use crate::statement::{int_column, text_column};
use crate::walk::deeper;
use mysql_parser::ast::{self, ExplainFormat, ExplainWhat, StatementKind};
use mysql_types::{Error, Result, Row, Value};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

impl Session {
    pub(crate) async fn explain(&mut self, e: &ast::Explain, params: &[(Value, mysql_types::Type)], more: bool, sink: &mut dyn Sink) -> Result<()> {
        if e.analyze || e.into.is_some() || e.schema.is_some() {
            return Err(Error::unsupported("EXPLAIN ANALYZE, INTO and FOR SCHEMA"));
        }
        let ExplainWhat::Statement(s) = &e.what else { return Err(Error::unsupported("EXPLAIN FOR CONNECTION")) };
        let env = self.env();
        self.explaining = true;
        let plan = self.plan_of(&env, s, params).await;
        self.explaining = false;
        self.statement_ended(&plan).await?;
        let (plan, kind) = plan?;
        match e.format {
            Some(ExplainFormat::Tree) => {
                let mut text = (String::new(), HashSet::new());
                if let Some(q) = &plan {
                    crate::bounds::bounded(&self.grown, &env.work, self.engine.work.statement_most(), || tree(&q.root, 0, &mut text))?;
                }
                self.table(&[text_column("EXPLAIN", 1024)], vec![vec![Value::str(&text.0)]], more, sink).await
            }
            Some(ExplainFormat::Json) => Err(Error::unsupported("EXPLAIN FORMAT=JSON")),
            Some(ExplainFormat::Traditional) | None => {
                let mut t = Lines { rows: vec![], next_id: 1, partitions: Value::Null, shown: Default::default() };
                match &plan {
                    Some(q) => crate::bounds::bounded(&self.grown, &env.work, self.engine.work.statement_most(), || t.query(q, kind))?,
                    // An INSERT of values reads nothing.
                    None => t.push(1, kind, Value::Null, "ALL", vec![Value::Null; 4], None, String::new()),
                }
                let mut columns = [
                    ("id", 0), ("select_type", 19), ("table", 64), ("partitions", 1024), ("type", 10), ("possible_keys", 4096), ("key", 64),
                    ("key_len", 4096), ("ref", 1024), ("rows", 0), ("filtered", 6), ("Extra", 255),
                ].map(|(n, w)| if w == 0 { int_column(n) } else { text_column(n, w) });
                for c in columns.iter_mut().skip(2) {
                    c.flags.set(crate::api::ColumnFlags::NOT_NULL, false);
                }
                self.table(&columns, t.rows, more, sink).await
            }
        }
    }

    /// The query of a statement, and what the first column of its lines calls it.
    async fn plan_of(&mut self, env: &mysql_types::Env, s: &ast::Statement, params: &[(Value, mysql_types::Type)]) -> Result<(Option<Query>, &'static str)> {
        use crate::bind::change::Source;
        use crate::names::Mode;
        use crate::statement::{Meant, What};
        let what = match &s.kind {
            StatementKind::Query(q) => What::Query(q),
            StatementKind::Insert(i) => What::Insert(i),
            StatementKind::Update(u) => What::Update(u),
            StatementKind::Delete(d) => What::Delete(d),
            _ => return Err(Error::unsupported("EXPLAIN of this statement")),
        };
        Ok(match (self.bind(env, params, Mode::Use, what).await?, &s.kind) {
            (Meant::Query(q), _) => (Some(q), "SIMPLE"),
            (Meant::Insert(i), _) => match i.source {
                Source::Query(q) => (Some(q), "SIMPLE"),
                Source::Values(_) => (None, "INSERT"),
            },
            (Meant::Target(t), StatementKind::Delete(_)) => (Some(t.query), "DELETE"),
            (Meant::Target(t), _) => (Some(t.query), "UPDATE"),
            _ => unreachable!("bound as what it is"),
        })
    }
}

struct Lines {
    rows: Vec<Row>,
    next_id: u64,
    /// Of the table whose line comes next.
    partitions: Value,
    /// A subquery that is a join by now is in the plan at both places: it is read at the first, and shown there. (Where
    /// they are in memory; the plan stays.)
    shown: HashMap<usize, u64>,
}

impl Lines {
    /// `key`: possible_keys, key, key_len, ref.
    #[allow(clippy::too_many_arguments, reason = "a line's columns")]
    fn push(&mut self, id: u64, kind: &str, table: Value, access: &str, key: Vec<Value>, rows: Option<f64>, extra: String) {
        let mut row = vec![Value::UInt(id), Value::str(kind), table, std::mem::replace(&mut self.partitions, Value::Null), if access.is_empty() { Value::Null } else { Value::str(access) }];
        row.extend(key);
        row.push(rows.map_or(Value::Null, |r| Value::UInt(r.max(1.0).round() as u64)));
        row.push(rows.map_or(Value::Null, |_| Value::str("100.00")));
        row.push(if extra.is_empty() { Value::Null } else { Value::str(&extra) });
        self.rows.push(row);
    }

    fn query(&mut self, q: &Query, kind: &str) {
        let id = self.next_id;
        self.next_id += 1;
        let kind = if kind == "SIMPLE" && !q.subqueries.is_empty() { "PRIMARY" } else { kind };
        self.node(&q.root, id, kind, vec![]);
        for s in q.subqueries.iter().filter(|s| !self.shown.contains_key(&(Arc::as_ptr(&s.query) as usize))).collect::<Vec<_>>() {
            self.query(&s.query, if s.once { "SUBQUERY" } else { "DEPENDENT SUBQUERY" });
        }
    }

    /// What stands over a table is said beside the first one read.
    fn node(&mut self, n: &Node, id: u64, kind: &str, notes: Vec<&'static str>) {
        deeper(|| self.node_here(n, id, kind, notes))
    }

    fn node_here(&mut self, n: &Node, id: u64, kind: &str, mut notes: Vec<&'static str>) {
        match &n.op {
            Op::One => self.push(id, kind, Value::Null, "", vec![Value::Null; 4], None, "No tables used".into()),
            Op::Nothing => self.push(id, kind, Value::Null, "", vec![Value::Null; 4], None, "Impossible WHERE".into()),
            Op::Scan(s) => self.scan(s, n, id, kind, notes),
            Op::Rows { .. } | Op::JsonTable { .. } | Op::Working { .. } => self.push(id, kind, Value::Null, "ALL", vec![Value::Null; 4], Some(n.rows), notes.join("; ")),
            Op::Derived { query, .. } => {
                // A common table that was named before has its lines already.
                let (known, next) = (self.shown.get(&(Arc::as_ptr(query) as usize)).copied(), self.next_id);
                let of = known.unwrap_or(next);
                self.push(id, kind, Value::str(&format!("<derived{of}>")), "ALL", vec![Value::Null; 4], Some(n.rows), notes.join("; "));
                if known.is_none() {
                    self.shown.insert(Arc::as_ptr(query) as usize, of);
                    self.query(query, "DERIVED");
                }
            }
            Op::Filter { input, .. } => {
                notes.insert(0, "Using where");
                self.node(input, id, kind, notes);
            }
            Op::Aggregate { input, keys, .. } => {
                if !keys.is_empty() {
                    notes.push("Using temporary");
                }
                self.node(input, id, kind, notes);
            }
            Op::Distinct { input, .. } | Op::Window { input, .. } => {
                notes.push("Using temporary");
                self.node(input, id, kind, notes);
            }
            Op::Sort { input, .. } => {
                notes.push("Using filesort");
                self.node(input, id, kind, notes);
            }
            Op::Project { input, .. } | Op::Limit { input, .. } => self.node(input, id, kind, notes),
            Op::NestedLoop { left, right, .. } => {
                self.node(left, id, kind, notes);
                self.node(right, id, kind, vec![]);
            }
            Op::HashJoin { left, right, .. } => {
                self.node(left, id, kind, notes);
                self.node(right, id, kind, vec!["Using join buffer (hash join)"]);
            }
            Op::Set { first, rest } => {
                self.query(first, if rest.is_empty() { kind } else { "PRIMARY" });
                rest.iter().for_each(|(_, _, q)| self.query(q, "UNION"));
            }
            Op::Recursive { base, step, .. } => {
                self.query(base, "PRIMARY");
                self.query(step, "RECURSIVE UNION");
            }
        }
    }

    fn scan(&mut self, s: &Scan, n: &Node, id: u64, kind: &str, mut notes: Vec<&'static str>) {
        let i = &s.table.indexes[s.index];
        let own = s.table.parts(i);
        let partitions = s.partitions.as_ref().map(|w| {
            // Known now, or only when the row it is looked up for is.
            let mut env = mysql_types::Env::default();
            let given = w.values().into_iter().map(|e| crate::partitions::constant(e, &mut env)).collect();
            let types: Vec<_> = s.table.columns.iter().filter_map(|c| c.ty.to_type().ok()).collect();
            s.table.partitioning.as_ref().map_or(String::new(), |p| p.names(&w.ids(given, &types, &mut env)))
        });
        self.partitions = partitions.map_or(Value::Null, |p| Value::str(&p));
        let (access, used) = match &s.access {
            Access::Found(search) => {
                let name = Value::str(&s.table.indexes[search.index].name);
                notes.insert(0, "Using where; Ft_hints: sorted");
                let key = vec![name.clone(), name, Value::str("0"), Value::str("const")];
                return self.push(id, kind, Value::str(&s.alias), "fulltext", key, Some(n.rows), notes.join("; "));
            }
            Access::Full if s.index == 0 => ("ALL", None),
            Access::Full => ("index", Some(own.len())),
            Access::Points(p) if p.len() == 1 => {
                let constant = p[0].iter().all(|e| e.slots().is_empty());
                (if constant { "const" } else { "eq_ref" }, Some(p[0].len()))
            }
            Access::Points(p) => ("range", Some(p[0].len())),
            Access::Ranges(r) => {
                let unbounded = |b: &std::ops::Bound<_>| matches!(b, std::ops::Bound::Unbounded);
                let equal = r.len() == 1 && unbounded(&r[0].low) && unbounded(&r[0].high) && r[0].like.is_none();
                (if equal { "ref" } else { "range" }, r.first().map(|r| r.prefix.len() + !equal as usize))
            }
        };
        let hidden = i.kind == IndexKind::Hidden;
        let key = match used.filter(|_| !hidden) {
            None => vec![Value::Null; 4],
            Some(parts) => {
                let length: u64 = own.iter().take(parts).filter_map(|p| s.table.column_by_id(p.column).map(|c| (c, p))).map(|(c, p)| {
                    let Ok(ty) = c.ty.to_type() else { return 0 };
                    let bytes = match (p.prefix, ty.max_bytes()) {
                        (Some(n), _) => n as u64 * ty.charset().max_len() as u64 + 2,
                        (None, Some(b)) => b + if ty.kind == mysql_types::Kind::Char { 0 } else { 2 },
                        (None, None) => match ty.kind {
                            mysql_types::Kind::TinyInt | mysql_types::Kind::Year => 1,
                            mysql_types::Kind::SmallInt => 2,
                            mysql_types::Kind::MediumInt | mysql_types::Kind::Date => 3,
                            mysql_types::Kind::Int | mysql_types::Kind::Float => 4,
                            _ => 8,
                        },
                    };
                    bytes + c.nullable as u64
                }).sum();
                let from = if matches!(access, "const" | "ref" | "eq_ref") { Value::str(&vec!["const"; parts].join(",")) } else { Value::Null };
                vec![Value::str(&i.name), Value::str(&i.name), Value::str(&length.to_string()), from]
            }
        };
        if !s.filter.is_empty() && !notes.contains(&"Using where") {
            notes.insert(0, "Using where");
        }
        if s.covering && s.index != 0 {
            notes.push("Using index");
        }
        self.push(id, kind, Value::str(&s.alias), access, key, Some(n.rows), notes.join("; "));
    }
}

/// `-> Filter: …  (cost=1.5 rows=3)`, a line for each step.
/// Its text, and the common tables that are in it already (where they are in memory; the plan stays).
type Drawn = (String, HashSet<usize>);

fn tree(n: &Node, depth: usize, out: &mut Drawn) {
    deeper(|| tree_here(n, depth, out))
}

fn tree_here(n: &Node, depth: usize, out: &mut Drawn) {
    let again = matches!(&n.op, Op::Derived { query, .. } if !out.1.insert(Arc::as_ptr(query) as usize));
    let what = match &n.op {
        Op::One => "Rows fetched before execution".to_string(),
        Op::Nothing => "Zero rows (Impossible WHERE)".into(),
        Op::Scan(s) => {
            let i = &s.table.indexes[s.index];
            let how = match &s.access {
                Access::Found(f) => format!("Full-text index search on {} using {}", s.alias, s.table.indexes[f.index].name),
                Access::Full if s.index == 0 => format!("Table scan on {}", s.alias),
                Access::Full => format!("Index scan on {} using {}", s.alias, i.name),
                Access::Points(_) => format!("Single-row index lookup on {} using {}", s.alias, i.name),
                Access::Ranges(_) => format!("Index range scan on {} using {}", s.alias, i.name),
            };
            if s.filter.is_empty() { how } else { format!("{how}, with filter") }
        }
        Op::Rows { .. } => "Rows made for the statement".into(),
        Op::JsonTable { .. } => "Materialize table function".into(),
        Op::Working { .. } => "Scan new records of the recursive table".into(),
        Op::Derived { .. } if again => "Materialize, as above".into(),
        Op::Derived { .. } => "Materialize".into(),
        Op::Filter { .. } => "Filter".into(),
        Op::NestedLoop { kind, .. } => format!("Nested loop {} join", join(*kind)),
        Op::HashJoin { kind, .. } => format!("{} hash join", join(*kind)),
        Op::Aggregate { keys, .. } => if keys.is_empty() { "Aggregate" } else { "Group aggregate" }.into(),
        Op::Window { .. } => "Window aggregate".into(),
        Op::Project { .. } => "Project".into(),
        Op::Distinct { .. } => "Remove duplicates".into(),
        Op::Sort { top, .. } => if top.is_some() { "Sort, limited" } else { "Sort" }.into(),
        Op::Limit { .. } => "Limit".into(),
        Op::Set { rest, .. } => if rest.is_empty() { "Subquery" } else { "Union materialize" }.into(),
        Op::Recursive { .. } => "Materialize recursive CTE".into(),
    };
    let _ = writeln!(out.0, "{}-> {what}  (cost={:.3} rows={})", "    ".repeat(depth), n.cost, n.rows.max(1.0).round());
    match &n.op {
        Op::Derived { .. } if again => {}
        Op::Derived { query, .. } => tree(&query.root, depth + 1, out),
        Op::Filter { input, .. } | Op::Aggregate { input, .. } | Op::Window { input, .. } | Op::Project { input, .. }
        | Op::Distinct { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => tree(input, depth + 1, out),
        Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => {
            tree(left, depth + 1, out);
            tree(right, depth + 1, out);
        }
        Op::Set { first, rest } => std::iter::once(first).chain(rest.iter().map(|(_, _, q)| q)).for_each(|q| tree(&q.root, depth + 1, out)),
        Op::Recursive { base, step, .. } => [base, step].into_iter().for_each(|q| tree(&q.root, depth + 1, out)),
        _ => {}
    }
}

fn join(k: Join) -> &'static str {
    match k {
        Join::Inner => "inner",
        Join::Left => "left",
    }
}
