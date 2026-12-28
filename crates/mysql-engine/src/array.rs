//! An index over the elements of a JSON array: `KEY z ((CAST(d->'$.z' AS UNSIGNED ARRAY)))`.
//!
//! Its hidden column has the elements as they were converted, an array of them; a row has one entry in the index for each
//! that is different, and none when there is none. So it can't be asked for anything but elements: a row may be missing
//! from it, or be in it many times. MEMBER OF, JSON_CONTAINS and JSON_OVERLAPS ask it, and they look at the converted
//! elements then, not at the document: a DATE is found where JSON has only the text of one. With a constant that isn't
//! exactly of the elements' type (`'12'`, `1.5` among integers) they look at the document as it is, without the index.
//!
//! **Not the same**: 8.4.13 converts such constants too, `JSON_CONTAINS(z, '[1.5]')` finds a 1 and a 2 there; and what it
//! answers depends on whether it uses the index.

use crate::plan::{Expr, ExprKind};
use crate::typing::Typing;
use mysql_parser::ast::CastType;
use mysql_types::json::{Doc, Json};
use mysql_types::{Collation, Decimal, Env, Error, Kind, Result, Type, Value, cast};
use std::sync::Arc;

/// What `CAST(… AS type ARRAY)` makes of a document, for the index of this name.
#[derive(Clone, Debug, PartialEq)]
pub struct Elements {
    pub ty: Type,
    pub index: String,
}

/// 1235 for CAST(… ARRAY) anywhere but as a whole part of an index.
pub fn elsewhere() -> Error {
    Error::unsupported("Use of CAST( .. AS .. ARRAY) outside of functional index in CREATE(non-SELECT)/ALTER TABLE or in general expressions")
}

/// The type of the elements, if there are arrays of it.
pub fn element_type(ty: &CastType) -> Result<Type> {
    let none = |what: &str| Err(Error::unsupported(format!("CAST-ing data to array of {what}")));
    match ty {
        CastType::Char { length: None, .. } | CastType::Binary(None) => return none("char/binary BLOBs"),
        CastType::Double => return none("DOUBLE"),
        CastType::Float => return none("FLOAT"),
        CastType::Year => return none("YEAR"),
        CastType::Json => return none("JSON"),
        CastType::Geometry(_) => return none("GEOMETRY"),
        _ => {}
    }
    let of = Typing { env: &Env::default() }.cast_type(ty)?;
    if of.is_blob() {
        return none("char/binary BLOBs");
    }
    // Texts in a document are equal when their characters are.
    Ok(if of.is_string() && !of.is_binary() { Type { collation: Collation::by_name("utf8mb4_bin")?, ..of } } else { of })
}

impl Elements {
    /// The elements of a document, converted; of a scalar itself. NULL of nothing.
    pub fn of(&self, v: &Value, env: &mut Env) -> Result<Value> {
        let Value::Json(d) = v else { return Ok(Value::Null) };
        let list = match &***d {
            Json::Array(a) => &a[..],
            Json::Object(_) => return Err(Error::unsupported("CAST-ing JSON OBJECT type to array")),
            one => std::slice::from_ref(one),
        };
        let held = env.work.take(d.heap_size())?;
        let out = list.iter().map(|j| self.converted(j, env)).collect::<Result<Vec<_>>>()?;
        Ok(Value::Json(Arc::new(Doc::new(Json::Array(out), held)?)))
    }

    fn converted(&self, j: &Json, env: &Env) -> Result<Json> {
        let invalid = || Error::new(3903, format!("Invalid JSON value for CAST for functional index '{}'.", self.index));
        let outside = || Error::new(3752, format!("Value is out of range for functional index '{}' at row {}", self.index, env.row.max(1)));
        let long = || Error::new(3907, format!("Data too long for functional index '{}'.", self.index));
        match j {
            Json::Array(_) | Json::Object(_) => return Err(Error::new(3908, format!("Cannot store an array or an object in a scalar key part of the index '{}'.", self.index))),
            Json::Null => return Err(invalid()),
            Json::String(s) if self.ty.is_string() && !self.ty.is_binary() => {
                return if s.chars().count() > self.ty.length as usize { Err(long()) } else { Ok(j.clone()) };
            }
            _ => {}
        }
        let mut env = env.clone();
        env.writing = false;
        env.warnings.clear();
        let document = Type::new(Kind::Json);
        let one = Value::Json(Arc::new(Doc::try_from(j.clone())?));
        if self.ty.is_integer() {
            let d = cast::cast(&one, &document, &Type::decimal(65, 0), &mut env)?;
            if env.warnings.count > 0 {
                return Err(invalid());
            }
            let Value::Decimal(d) = d else { return Err(invalid()) };
            // (A number past every integer is a double in a document.)
            if let (Json::Double(_), true) = (j, d.to_i128().is_none_or(|n| u64::try_from(n).is_err() && i64::try_from(n).is_err())) {
                return Err(Error::new(3904, format!("Out of range JSON value for CAST for functional index '{}'.", self.index)));
            }
            let n = d.to_i128().ok_or_else(outside)?;
            return match self.ty.unsigned {
                true => u64::try_from(n).map(Json::UInt),
                false => i64::try_from(n).map(Json::Int),
            }.map_err(|_| outside());
        }
        // (20240101 is a day too.)
        let number = match j {
            Json::Int(n) => Some((Value::Int(*n), Type::int(Kind::BigInt, false))),
            Json::UInt(n) => Some((Value::UInt(*n), Type::int(Kind::BigInt, true))),
            _ => None,
        };
        let made = match number {
            Some((v, ty)) if self.ty.is_temporal() => cast::cast(&v, &ty, &self.ty, &mut env)?,
            _ => cast::cast(&one, &document, &self.ty, &mut env)?,
        };
        if made.is_null() || env.warnings.count > 0 {
            return Err(match env.warnings.kept.first().map(|w| w.code) {
                Some(1264 | 1690) => outside(),
                _ if self.ty.is_temporal() && matches!(j, Json::String(_)) => Error::new(3751, format!("Data truncated for functional index '{}' at row {}", self.index, env.row.max(1))),
                _ if self.ty.is_string() && !made.is_null() => long(),
                _ => invalid(),
            });
        }
        Ok((**cast::to_json_scalar(&made, &self.ty, &mut env)?).clone())
    }
}

/// Each converted element as a value of its type, for a key.
pub fn values(v: &Value, ty: &Type) -> Vec<Value> {
    let Value::Json(d) = v else { return vec![] };
    let Json::Array(list) = &***d else { return vec![] };
    list.iter().filter_map(|j| value(j, ty)).collect()
}

/// An element of a document as one of `ty`, if it's exactly one.
fn value(j: &Json, ty: &Type) -> Option<Value> {
    let whole = |n: i128| match ty.unsigned {
        true => u64::try_from(n).ok().map(Value::UInt),
        false => i64::try_from(n).ok().map(Value::Int),
    };
    let exact = |d: Decimal| d.round(ty.scale).ok().filter(|k| *k == d && k.fits(ty.length, ty.scale)).map(Value::Decimal);
    Some(match (j, ty.kind) {
        (Json::Int(n), _) if ty.is_integer() => whole(*n as i128)?,
        (Json::UInt(n), _) if ty.is_integer() => whole(*n as i128)?,
        (Json::Int(n), Kind::Decimal) => exact(Decimal::from(*n))?,
        (Json::UInt(n), Kind::Decimal) => exact(Decimal::from(*n))?,
        (Json::Decimal(d), Kind::Decimal) => exact(*d)?,
        (Json::Double(r), Kind::Decimal) => exact(Decimal::from_f64(*r)?)?,
        (Json::String(s), _) if ty.is_string() && !ty.is_binary() => Value::bytes(s.as_bytes().to_vec()),
        (Json::Opaque(_, b), _) if ty.is_binary() => Value::Bytes(b.clone()),
        (Json::Date(d), Kind::Date) | (Json::DateTime(d), Kind::DateTime) => Value::DateTime(*d),
        (Json::Time(t), Kind::Time) => Value::Time(*t),
        _ => return None,
    })
}

/// What a condition asks the index of a column for: elements that a row it holds for has one of. `None` when that isn't
/// known, or one of them isn't exactly of the elements' type. `column` is where the array stands.
pub fn asked(e: &Expr, column: impl Fn(&Expr) -> bool, ty: &Type) -> Option<Vec<Value>> {
    let ExprKind::Call { function, args } = &e.kind else { return None };
    let mut env = Env::default();
    match (function.0.name(), &args[..]) {
        ("member of", [x, a]) if column(a) => {
            let ExprKind::Const(v) = &x.kind else { return None };
            Some(vec![value(&**cast::to_json_scalar(v, &x.ty, &mut env).ok()?, ty)?])
        }
        // Every one has to be there.
        ("json_contains", [a, d]) if column(a) => document(d, ty, &mut env),
        ("json_overlaps", [a, d]) if column(a) => document(d, ty, &mut env),
        ("json_overlaps", [d, a]) if column(a) => document(d, ty, &mut env),
        _ => None,
    }
}

fn document(e: &Expr, ty: &Type, env: &mut Env) -> Option<Vec<Value>> {
    let ExprKind::Const(v) = &e.kind else { return None };
    if v.is_null() || !(e.ty.is_string() || e.ty.kind == Kind::Json) {
        return None;
    }
    let d = cast::to_json(v, &e.ty, env).ok()?;
    let list = match &**d {
        Json::Array(a) => &a[..],
        one => std::slice::from_ref(one),
    };
    if list.is_empty() { None } else { list.iter().map(|j| value(j, ty)).collect() }
}
