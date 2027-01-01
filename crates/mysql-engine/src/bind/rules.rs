//! What a table's own definition says of a row: `DEFAULT (…)`, generated columns, CHECK. Each is kept
//! as text and bound over the table's row, whose slots are its columns.

use super::*;
use crate::catalog::{self, DefaultValue};
use crate::userlocks::LockCall;
use crate::walk;
use mysql_parser::ast::StatementKind;
use mysql_types::func::Volatility;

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

/// Where an expression of a definition stands, by the name of the column or the constraint. Whoever
/// writes to the table evaluates it, and it may be somebody else's: nothing of the writer's session is
/// in it that the server doesn't allow there too.
pub(super) enum Definition {
    Default(String),
    Generated(String),
    Check(String),
    /// A functional index's, by the index's name.
    Part(String),
}

/// Built-in functions that say something else each time, or to each session, and may be called all the
/// same. Whatever isn't always the same and isn't here is refused.
const IN_DEFAULTS: &str = "connection_id curdate current_role current_user curtime database now rand random_bytes roles_graphml \
    statement_digest statement_digest_text sysdate unix_timestamp user utc_date utc_time utc_timestamp uuid uuid_short";
const IN_CHECKS: &str = "random_bytes statement_digest statement_digest_text sysdate";

/// A subquery that says something of a variable.
fn names_a_variable(e: &ast::Expr) -> bool {
    struct Variables(bool);
    impl walk::Names for Variables {
        fn column(&mut self, _: &mut ast::ColumnName) {}
        fn table(&mut self, _: &mut ast::NamedTable) {}
        fn items(&mut self, _: &mut Vec<ast::SelectItem>) {}
        fn join(&mut self, _: &mut ast::Join) {}
        fn variable(&mut self) {
            self.0 = true;
        }
    }
    let mut found = Variables(false);
    walk::expr(&mut e.clone(), &mut found);
    found.0
}

/// 3769 for a column's default with a subquery, which is said before anything is looked for.
pub fn check_default(c: &ast::ColumnDef) -> Result<(), Error> {
    use ast::ExprKind as A;
    let Some(ast::ColumnDefault::Expr(e)) = &c.default else { return Ok(()) };
    let is_query = |e: &ast::Expr| matches!(e.kind, A::Subquery(_) | A::Exists(_) | A::InQuery { .. } | A::Quantified { .. });
    if walk::any(e, &mut { is_query }) && !names_a_variable(e) { Err(Definition::Default(c.name.name.clone()).nothing_else()) } else { Ok(()) }
}

impl Definition {
    fn starts(&self) -> String {
        match self {
            Definition::Default(c) => format!("Default value expression of column '{c}'"),
            Definition::Generated(c) => format!("Expression of generated column '{c}'"),
            Definition::Check(c) => format!("An expression of a check constraint '{c}'"),
            Definition::Part(i) => format!("Expression of functional index '{i}'"),
        }
    }

    fn disallowed(&self, function: &str) -> Error {
        let (code, a) = match self {
            Definition::Part(_) => return self.nothing_else(),
            Definition::Default(_) => (3770, "a "),
            Definition::Generated(_) => (3763, "a "),
            Definition::Check(_) => (3814, ""),
        };
        Error::new(code, format!("{} contains {a}disallowed function: {function}.", self.starts()))
    }

    /// A subquery's or a parameter's error.
    pub fn nothing_else(&self) -> Error {
        let (code, a) = match self {
            Definition::Default(_) => (3769, "a "),
            Definition::Generated(_) => (3102, "a "),
            Definition::Check(_) => (3815, ""),
            Definition::Part(_) => (3758, "a "),
        };
        Error::new(code, format!("{} contains {a}disallowed function.", self.starts()))
    }

    /// What else than a function may stand there, before it is bound.
    pub fn takes(&self, e: &ast::Expr) -> Result<(), Error> {
        use ast::ExprKind as A;
        let is_query = |e: &A| matches!(e, A::Subquery(_) | A::Exists(_) | A::InQuery { .. } | A::Quantified { .. });
        match &e.kind {
            k if matches!(k, A::UserVar(_) | A::AssignUserVar { .. } | A::SystemVar { .. }) || is_query(k) && names_a_variable(e) => Err(match self {
                Definition::Default(c) | Definition::Generated(c) | Definition::Part(c) => Error::new(3772, format!("Default value expression of column '{c}' cannot refer user or system variables.")),
                Definition::Check(_) => Error::new(3816, format!("{} cannot refer to a user or system variable.", self.starts())),
            }),
            A::Param(_) => Err(self.nothing_else()),
            A::Match { .. } => Err(self.disallowed("match")),
            A::Values(_) => Err(self.disallowed("values")),
            // What a subquery names isn't looked for: whether it is there would be told to anybody.
            k if is_query(k) => Err(self.nothing_else()),
            // (Those that say so themselves; and functions: `calls`.)
            A::Aggregate(_) | A::Window(_) | A::Func { .. } => Ok(()),
            A::Literal(_) | A::Column(_) | A::And(_) | A::Or(_) | A::Not(_) | A::Unary { .. } | A::Binary { .. } | A::IsNull { .. } | A::IsTruth { .. } | A::Between { .. }
            | A::InList { .. } | A::Like { .. } | A::MemberOf { .. } | A::Row(_) | A::Case { .. } | A::Cast { .. } | A::ConvertUsing { .. } | A::Collate { .. } | A::DateAdd { .. }
            | A::TimestampDiff { .. } | A::Extract { .. } | A::GetFormat { .. } | A::Trim { .. } | A::Char { .. } | A::WeightString { .. } | A::JsonValue(_) | A::Default(_) => Ok(()),
            A::UserVar(_) | A::AssignUserVar { .. } | A::SystemVar { .. } | A::Subquery(_) | A::Exists(_) | A::InQuery { .. } | A::Quantified { .. } => unreachable!("above"),
        }
    }

    pub fn calls(&self, name: &ast::ObjectName) -> Result<(), Error> {
        let quoted = crate::show::quoted;
        let f = name.name.name.to_ascii_lowercase();
        if let Some(s) = &name.schema {
            return Err(self.disallowed(&format!("{}.{}", quoted(&s.name), quoted(&name.name.name))));
        }
        let own = LockCall::by_name(&f).is_some();
        if !own && !Typing::is_builtin(&f) {
            return Err(self.disallowed(&quoted(&name.name.name)));
        }
        let among = |list: &str| list.split_whitespace().any(|n| n == f);
        let may = match mysql_types::func::volatility(&f) {
            _ if own => false,
            Some(Volatility::Immutable) => true,
            _ => match self {
                Definition::Default(_) => among(IN_DEFAULTS),
                Definition::Generated(_) | Definition::Part(_) => false,
                Definition::Check(_) => among(IN_CHECKS),
            },
        };
        match &f[..] {
            _ if may => Ok(()),
            "version" | "icu_version" => Err(self.disallowed(&format!("{f}()"))),
            _ => Err(self.disallowed(&f)),
        }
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
                    self.definition = Some(Definition::Default(c.name.clone()));
                    out.defaults.push((at, self.for_a_column(text, "default value expression")?));
                }
                if let Some(g) = &c.generated {
                    let index = table.indexes.iter().find(|i| g.part && i.parts.iter().any(|p| p.column == c.id));
                    let (its, clause) = match index {
                        Some(i) => (Definition::Part(i.name.clone()), "functional index"),
                        None => (Definition::Generated(c.name.clone()), "generated column function"),
                    };
                    self.definition = Some(its);
                    // (An index has what the expression shows.)
                    out.generated.push((at, if g.part { self.kept(&g.expr, clause)? } else { self.for_a_column(&g.expr, clause)? }));
                }
            }
            for c in &table.checks {
                self.definition = Some(Definition::Check(c.name.clone()));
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
        self.definition = None;
        self.blocks.pop();
        bound?;
        Ok(out)
    }

    /// One whose value goes into a column: a number with the digits that it has.
    fn for_a_column(&mut self, text: &str, clause: &'static str) -> Bound<Expr> {
        self.keeping(true, |b| b.kept_as(text, clause, |b, written, e| {
            typing::with_its_digits(e);
            b.says_where_from(written, e);
        }))
    }

    /// An expression kept as text. It is the table's: a program's variables aren't in sight, and nothing of it
    /// stands in the statement.
    pub(super) fn kept(&mut self, text: &str, clause: &'static str) -> Bound<Expr> {
        self.kept_as(text, clause, |_, _, _| {})
    }

    fn kept_as(&mut self, text: &str, clause: &'static str, then: impl FnOnce(&Self, &ast::Expr, &mut Expr)) -> Bound<Expr> {
        let sql = format!("DO {text}");
        let parsed = mysql_parser::parse(sql.as_bytes(), &mysql_parser::Mode::default()).map_err(crate::error::from_parser)?;
        let StatementKind::Do(list) = &parsed.statement.kind else { return Err(Error::new(1033, "Incorrect information in the catalog: an expression").into()) };
        // (Nor does a view that is being made note its names: places in this text are others in its own.)
        let (locals, text, resolved) = (self.settings.locals.take(), std::mem::take(&mut self.settings.text), self.resolved.take());
        let mut bound = self.during(clause, Phase::Input, |b| b.expr(&list[0]));
        if let Ok(e) = &mut bound {
            then(self, &list[0], e);
        }
        (self.settings.locals, self.settings.text, self.resolved) = (locals, text, resolved);
        bound
    }
}

const CHECK: &str = "check constraint";
