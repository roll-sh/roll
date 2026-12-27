//! `JSON_VALUE` and `JSON_TABLE`: what a path finds in a document as a column's value, and what is
//! given when it finds nothing (ON EMPTY) or something that is no such value (ON ERROR).

use crate::exec::work::Charge;
use mysql_types::func::json_value;
use mysql_types::json::{Doc, Json};
use mysql_types::json_path::Path;
use mysql_types::{Env, Error, Kind, Result, Row, Type, Value, cast};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum Otherwise {
    Null,
    Error,
    /// Of the column's type already.
    Value(Value),
}

/// One value of a document.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub path: Path,
    pub ty: Type,
    pub on_empty: Otherwise,
    pub on_error: Otherwise,
    /// A column of JSON_TABLE; `None` is JSON_VALUE.
    pub column: Option<String>,
}

#[derive(Clone, Debug)]
pub struct JsonTable {
    pub path: Path,
    pub columns: Vec<JsonColumn>,
    /// Columns in all, those nested too.
    pub width: usize,
}

/// `usize`: the column's place in the row.
#[derive(Clone, Debug)]
pub enum JsonColumn {
    Ordinality(usize),
    Pick(usize, Pick),
    Exists(usize, Type, Path),
    Nested(Path, Vec<JsonColumn>),
}

fn not_scalar(column: &str) -> Error {
    Error::new(3666, format!("Can't store an array or an object in the scalar JSON_TABLE column '{column}'"))
}

/// A value as a document; `None` is NULL.
pub fn document(v: &Value, ty: &Type, env: &mut Env) -> Result<Option<Arc<Doc>>> {
    Ok(match cast::cast(v, ty, &Type::new(Kind::Json), env)? {
        Value::Json(j) => Some(j),
        _ => None,
    })
}

impl Pick {
    /// `JSON_VALUE` of a value that may be no document.
    pub fn of_value(&self, v: &Value, ty: &Type, env: &mut Env) -> Result<Value> {
        match document(v, ty, env) {
            Ok(Some(doc)) => self.of(&doc, env),
            Ok(None) => Ok(Value::Null),
            Err(e) if e.ends_statement() => Err(e),
            Err(e) => self.otherwise(&self.on_error, || e),
        }
    }

    pub fn of(&self, doc: &Json, env: &mut Env) -> Result<Value> {
        let found = self.path.find(doc, &mut env.work)?;
        let one = match found[..] {
            [one] => one,
            [] => return self.otherwise(&self.on_empty, || match &self.column {
                Some(c) => Error::new(3665, format!("Missing value for JSON_TABLE column '{c}'")),
                None => Error::new(3966, "No value was found by 'json_value' on the specified path."),
            }),
            _ => return self.otherwise(&self.on_error, || match &self.column {
                Some(c) => not_scalar(c),
                None => Error::new(3967, "More than one value was found by 'json_value' on the specified path."),
            }),
        };
        if let (Some(c), Json::Array(_) | Json::Object(_), false) = (&self.column, one, self.ty.kind == Kind::Json) {
            return self.otherwise(&self.on_error, || not_scalar(c));
        }
        // A value that had to be changed is an error here, not a warning.
        let before = std::mem::take(&mut env.warnings);
        let made = json_value(doc, &self.path, &self.ty, env);
        let said = std::mem::replace(&mut env.warnings, before);
        match made {
            Ok(v) if said.count == 0 => Ok(v.unwrap_or(Value::Null)),
            Err(e) if e.ends_statement() => Err(e),
            _ => self.otherwise(&self.on_error, || match &self.column {
                Some(c) if self.ty.is_integer() && matches!(one, Json::String(_)) => Error::new(3156, format!("Invalid JSON value for CAST to INTEGER from column {c} at row 1")),
                Some(c) => Error::new(3669, format!("Value is out of range for JSON_TABLE's column '{c}'")),
                None => {
                    let ty = match self.ty.is_integer() {
                        true if self.ty.unsigned => "UNSIGNED".to_string(),
                        true => "SIGNED".to_string(),
                        false => self.ty.sql().split(['(', ' ']).next().unwrap_or_default().to_uppercase(),
                    };
                    Error::new(1690, format!("{ty} value is out of range in 'json_value'"))
                }
            }),
        }
    }

    fn otherwise(&self, o: &Otherwise, e: impl FnOnce() -> Error) -> Result<Value> {
        match o {
            Otherwise::Null => Ok(Value::Null),
            Otherwise::Value(v) => Ok(v.clone()),
            Otherwise::Error => Err(e()),
        }
    }
}

impl JsonTable {
    pub fn rows(&self, doc: &Json, env: &mut Env, charge: &mut Charge) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        rows(&self.path, &self.columns, doc, &vec![Value::Null; self.width], &mut out, env, charge)?;
        Ok(out)
    }
}

/// A row for each place the path finds; of its nested columns' rows one each, first those of the
/// first NESTED, then those of the next, or one of NULLs when none has any.
fn rows(path: &Path, columns: &[JsonColumn], doc: &Json, base: &Row, out: &mut Vec<Row>, env: &mut Env, charge: &mut Charge) -> Result<()> {
    for (n, &at) in path.find(doc, &mut env.work)?.iter().enumerate() {
        let mut row = base.clone();
        for c in columns {
            match c {
                JsonColumn::Ordinality(to) => row[*to] = Value::Int(n as i64 + 1),
                JsonColumn::Pick(to, p) => row[*to] = p.of(at, env)?,
                JsonColumn::Exists(to, ty, p) => {
                    let there = Value::bool(!p.find(at, &mut env.work)?.is_empty());
                    row[*to] = cast::cast(&there, &crate::typing::int_type(1), ty, env)?;
                }
                JsonColumn::Nested(..) => {}
            }
        }
        let before = out.len();
        for c in columns {
            if let JsonColumn::Nested(p, inner) = c {
                crate::walk::deeper(|| rows(p, inner, at, &row, out, env, charge))?;
            }
        }
        if out.len() == before {
            charge.row(&row)?;
            out.push(row);
        }
    }
    Ok(())
}
