//! What a table's own definition says of a row: `DEFAULT (…)`, generated columns, CHECK. Each is kept
//! as text and bound over the table's row, whose slots are its columns.

use super::*;
use crate::catalog::{self, DefaultValue};
use crate::walk;
use mysql_parser::ast::StatementKind;

/// By place in the row, in the columns' order.
#[derive(Default)]
pub struct Rules {
    pub defaults: Vec<(usize, Expr)>,
    pub generated: Vec<(usize, Expr)>,
    /// Those enforced, by name.
    pub checks: Vec<(String, Expr)>,
    /// Which partition the row is in.
    pub partition: Option<(usize, Expr)>,
}

impl Rules {
    /// Nothing to do for a row: most tables.
    pub fn is_empty(&self) -> bool {
        self.defaults.is_empty() && self.generated.is_empty() && self.checks.is_empty() && self.partition.is_none()
    }
}

impl Binder<'_> {
    pub fn rules(&mut self, table: &Arc<catalog::Table>) -> Bound<Rules> {
        let mut out = Rules::default();
        if let (Some(p), Some(placed)) = (&table.partitioning, self.placed(table)?) {
            let at = table.columns.iter().position(|c| c.id == p.column).expect("a partitioned table has the column");
            let args = placed.args();
            out.partition = Some((at, typing::of(ExprKind::Partition(placed, args), Type::int(mysql_types::Kind::Int, true), false)));
        }
        self.blocks.push(Block::default());
        let bound = (|| -> Bound<()> {
            self.add_table(table, table.name.clone(), Some(table.schema.clone()))?;
            for (at, c) in table.columns.iter().enumerate() {
                if let Some(DefaultValue::Expr(text)) = &c.default {
                    self.refuses = Some((3770, format!("Default value expression of column '{}' contains a disallowed function", c.name)));
                    out.defaults.push((at, self.kept(text, "default value expression")?));
                }
                if let Some(g) = &c.generated {
                    self.refuses = Some((3763, format!("Expression of generated column '{}' contains a disallowed function", c.name)));
                    out.generated.push((at, self.kept(&g.expr, "generated column function")?));
                }
            }
            for c in &table.checks {
                self.refuses = Some((3814, format!("An expression of a check constraint '{}' contains disallowed function", c.name)));
                let e = self.kept(&c.expr, CHECK).map_err(|e| match e {
                    Fail::Error(e) if e.code == 1054 => {
                        let column = e.message.split('\'').nth(1).unwrap_or_default().to_string();
                        Error::new(3820, format!("Check constraint '{}' refers to non-existing column '{column}'.", c.name)).into()
                    }
                    e => e,
                })?;
                if c.enforced {
                    out.checks.push((c.name.clone(), e));
                }
            }
            Ok(())
        })();
        self.refuses = None;
        let b = self.blocks.pop().unwrap();
        bound?;
        if !b.subqueries.is_empty() {
            return Err(Error::unsupported("a subquery in a table's definition").into());
        }
        Ok(out)
    }

    /// An expression kept as text.
    pub(super) fn kept(&mut self, text: &str, clause: &'static str) -> Bound<Expr> {
        let sql = format!("DO {text}");
        let parsed = mysql_parser::parse(sql.as_bytes(), &mysql_parser::Mode::default()).map_err(crate::error::from_parser)?;
        walk::check_kept(parsed.height)?;
        let StatementKind::Do(list) = &parsed.statement.kind else { return Err(Error::new(1033, "Incorrect information in the catalog: an expression").into()) };
        self.during(clause, Phase::Input, |b| b.expr(&list[0]))
    }
}

const CHECK: &str = "check constraint";
