//! `JSON_VALUE` and `JSON_TABLE`.

use super::query::renamed;
use super::*;
use crate::ddl;
use crate::json::{JsonColumn, JsonTable, Otherwise, Pick};
use crate::plan::{Node, Op, Origin, Output};
use crate::planner::{Item, Tree};
use crate::typing;
use mysql_types::json_path::Path;
use mysql_types::{Collation, Env, Value, cast};

/// NESTED in NESTED.
const MAX_NESTED: usize = 16;

impl Binder<'_> {
    pub(super) fn json_value(&mut self, j: &ast::JsonValue) -> Bound<Expr> {
        let doc = self.expr(&j.doc)?;
        let ExprKind::Const(Value::Bytes(path)) = self.expr(&j.path)?.kind else { return Err(Error::unsupported("a JSON path that isn't a constant").into()) };
        let ty = j.returning.as_ref().map_or(Ok(Type::varchar(512, Collation::DEFAULT)), |t| self.types.cast_type(t))?;
        let mut of = |o: &Option<ast::OnJson>| self.otherwise(o, &ty, |v, from, env| cast::cast(v, from, &ty, env));
        let (on_empty, on_error) = (of(&j.on_empty)?, of(&j.on_error)?);
        let pick = Pick { path: json_path(&path)?, ty: ty.clone(), on_empty, on_error, column: None };
        Ok(typing::of(ExprKind::JsonValue(Box::new(doc), Arc::new(pick)), ty, true))
    }

    fn otherwise(&mut self, o: &Option<ast::OnJson>, to: &Type, make: impl FnOnce(&Value, &Type, &mut Env) -> Result<Value, Error>) -> Bound<Otherwise> {
        Ok(match o {
            None | Some(ast::OnJson::Null) => Otherwise::Null,
            Some(ast::OnJson::Error) => Otherwise::Error,
            Some(ast::OnJson::Default(e)) => {
                let e = self.expr(e)?;
                let ExprKind::Const(v) = &e.kind else { return Err(Error::unsupported("a DEFAULT that isn't a constant").into()) };
                let mut env = self.types.env.clone();
                env.warnings.clear();
                let made = make(v, &e.ty, &mut env)?;
                if env.warnings.count > 0 {
                    return Err(Error::new(1067, format!("Invalid default value for '{}'", to.sql())).into());
                }
                Otherwise::Value(made)
            }
        })
    }

    /// `JSON_TABLE(doc, path COLUMNS (…)) AS t`: the document may be a column of a table before it.
    pub(super) fn json_table(&mut self, j: &ast::JsonTable, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        if !self.missing.is_empty() {
            // Names can't be looked up yet. The binder comes here again.
            return Ok((Tree::Item(usize::MAX), vec![]));
        }
        let (doc, b) = self.derived(true, |s| {
            s.blocks.push(Block { clause: "a table function argument", ..Block::default() });
            let doc = s.expr(&j.doc);
            let b = s.blocks.pop().unwrap();
            Ok((doc?, b))
        })?;
        let mut columns = Vec::new();
        let made = self.json_columns(&j.columns, &mut columns, 1)?;
        let table = Arc::new(JsonTable { path: json_path(&j.path)?, columns: made, width: columns.len() });
        let root = Node { op: Op::JsonTable { doc, table }, rows: 2.0, cost: 1.0 };
        let query = Query::new(root, columns.len(), columns, b.subqueries.into());
        self.derived_item(renamed(query, &[])?, b.reads, j.alias.name.clone(), items)
    }

    fn json_columns(&mut self, list: &[ast::JsonTableColumn], out: &mut Vec<Output>, depth: usize) -> Bound<Vec<JsonColumn>> {
        use ast::JsonTableColumn as C;
        let mut made = Vec::with_capacity(list.len());
        for c in list {
            let at = out.len();
            let mut column = |name: &Ident, ty: &Type| {
                out.push(Output { name: name.name.clone(), ty: ty.clone(), strength: typing::strength(ty), nullable: true, source: None, origin: Origin::Computed, handed: None });
            };
            made.push(match c {
                C::Ordinality(name) => {
                    column(name, &Type::int(mysql_types::Kind::Int, true));
                    JsonColumn::Ordinality(at)
                }
                C::Path { name, ty, path, on_empty, on_error } => {
                    let ty = self.json_type(ty, name)?;
                    column(name, &ty);
                    // What DEFAULT gives is a document of its own: `DEFAULT '"text"'`.
                    let mut of = |o: &Option<ast::OnJson>| self.otherwise(o, &ty, |v, from, env| {
                        let Some(doc) = crate::json::document(v, from, env)? else { return Ok(Value::Null) };
                        let all = Path { legs: vec![] };
                        Ok(mysql_types::func::json_value(&doc, &all, &ty, env)?.unwrap_or(Value::Null))
                    });
                    let (on_empty, on_error) = (of(on_empty)?, of(on_error)?);
                    JsonColumn::Pick(at, Pick { path: json_path(path)?, ty, on_empty, on_error, column: Some(name.name.clone()) })
                }
                C::Exists { name, ty, path } => {
                    let ty = self.json_type(ty, name)?;
                    column(name, &ty);
                    JsonColumn::Exists(at, ty, json_path(path)?)
                }
                C::Nested { path, columns } => {
                    if depth > MAX_NESTED {
                        return Err(Error::new(3670, format!("More than supported {MAX_NESTED} NESTED PATHs were found in JSON_TABLE")).into());
                    }
                    JsonColumn::Nested(json_path(path)?, self.json_columns(columns, out, depth + 1)?)
                }
            });
        }
        Ok(made)
    }

    fn json_type(&self, ty: &ast::DataType, name: &Ident) -> Bound<Type> {
        Ok(ddl::data_type(ty, &name.name, Collation::DEFAULT, &mut self.types.env.clone())?.0)
    }
}

fn json_path(b: &[u8]) -> Result<Path, Error> {
    let text = std::str::from_utf8(b).map_err(|_| Error::new(3143, "Invalid JSON path expression. The error is around character position 1."))?;
    Path::parse(text)
}
