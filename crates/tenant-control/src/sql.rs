//! SQL as `query` takes it, and the values it takes and answers (docs/sqlite/http-api.md and
//! docs/mysql/http-api.md, "SQL values").

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use crate::{Error, Result};

pub const MAX_STATEMENTS: usize = 100;

/// A value with its type in the database. What JSON has no form for (MySQL's decimals and dates)
/// is text.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Integer(i128),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

/// The integers a JSON number carries exactly through JavaScript: up to 2^53.
const EXACT: i128 = 1 << 53;

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => s.serialize_unit(),
            Value::Integer(i) if (-EXACT..=EXACT).contains(i) => s.serialize_i64(*i as i64),
            Value::Integer(i) => json!({ "integer": i.to_string() }).serialize(s),
            Value::Real(f) if f.is_finite() => s.serialize_f64(*f),
            // Neither database has a NaN.
            Value::Real(f) => json!({ "real": if *f > 0.0 { "inf" } else { "-inf" } }).serialize(s),
            Value::Text(t) => s.serialize_str(t),
            Value::Blob(b) => json!({ "blob": BASE64.encode(b) }).serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        use serde_json::Value as J;
        let bad = |what: &str| D::Error::custom(format!("a value is null, a number, a string, true, false, {{\"integer\": \"…\"}}, {{\"real\": \"inf\"}} or {{\"blob\": \"<base64>\"}}: {what}"));
        Ok(match J::deserialize(d)? {
            J::Null => Value::Null,
            J::Bool(b) => Value::Integer(b.into()),
            J::Number(n) => match (n.as_i128(), n.as_f64()) {
                (Some(i), _) => Value::Integer(i),
                (None, Some(f)) => Value::Real(f),
                (None, None) => return Err(bad("a number out of range")),
            },
            J::String(s) => Value::Text(s),
            J::Object(o) if o.len() == 1 => {
                let (kind, v) = o.iter().next().expect("one field");
                match (kind.as_str(), v.as_str().unwrap_or_default()) {
                    ("integer", i) => Value::Integer(i.parse().map_err(|_| bad("not an integer"))?),
                    ("real", "inf") => Value::Real(f64::INFINITY),
                    ("real", "-inf") => Value::Real(f64::NEG_INFINITY),
                    ("blob", b) if v.is_string() => Value::Blob(BASE64.decode(b).map_err(|_| bad("not base64"))?),
                    _ => return Err(bad("an object of another kind")),
                }
            }
            _ => return Err(bad("something else")),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Params {
    Positions(Vec<Value>),
    /// Without their `:`, `@` or `$`.
    Names(std::collections::BTreeMap<String, Value>),
}

impl Default for Params {
    fn default() -> Self {
        Params::Positions(Vec::new())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Statement {
    pub sql: String,
    #[serde(default)]
    pub params: Params,
}

impl Query {
    /// Statements of roll's own, that only read.
    pub fn reading(statements: Vec<Statement>) -> Self {
        Self { statements, read_only: true, accounts: false, schema: None, own: false }
    }
}

impl Statement {
    pub fn new(sql: impl Into<String>) -> Self {
        Self { sql: sql.into(), params: Params::default() }
    }
}

/// Statements that run as one transaction.
#[derive(Clone, Debug)]
pub struct Query {
    pub statements: Vec<Statement>,
    /// The database itself refuses to write.
    pub read_only: bool,
    /// It may change MySQL's users and privileges: the caller may administer the database.
    pub accounts: bool,
    /// MySQL's current database.
    pub schema: Option<String>,
    /// roll asks, to let somebody in or throw them out: it doesn't stand behind clients' queries.
    pub own: bool,
}

/// The body of `query`: one statement, or several.
#[derive(Debug, Deserialize)]
pub struct QueryBody {
    sql: Option<String>,
    #[serde(default)]
    params: Params,
    statements: Option<Vec<Statement>>,
    #[serde(default)]
    read_only: bool,
    schema: Option<String>,
}

impl QueryBody {
    pub fn query(self) -> Result<Query> {
        let statements = match (self.sql, self.statements) {
            (Some(sql), None) => vec![Statement { sql, params: self.params }],
            (None, Some(s)) if (1..=MAX_STATEMENTS).contains(&s.len()) => s,
            (None, Some(_)) => return Err(Error::Invalid(format!("statements: 1 to {MAX_STATEMENTS}"))),
            _ => return Err(Error::Invalid("give either sql or statements".into())),
        };
        Ok(Query { statements, read_only: self.read_only, accounts: false, schema: self.schema, own: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_their_type_through_json() {
        let all = vec![
            Value::Null,
            Value::Integer(EXACT),
            Value::Integer(i64::MIN.into()),
            Value::Integer(u64::MAX.into()),
            Value::Real(1.5),
            Value::Real(f64::NEG_INFINITY),
            Value::Text("é".into()),
            Value::Blob(vec![0, 255]),
        ];
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(text, r#"[null,9007199254740992,{"integer":"-9223372036854775808"},{"integer":"18446744073709551615"},1.5,{"real":"-inf"},"é",{"blob":"AP8="}]"#);
        assert_eq!(serde_json::from_str::<Vec<Value>>(&text).unwrap(), all);
        assert_eq!(serde_json::from_str::<Vec<Value>>("[true, 1.0]").unwrap(), [Value::Integer(1), Value::Real(1.0)]);
        for bad in [r#"[{"integer":"x"}]"#, r#"[{"blob":"*"}]"#, r#"[{"blob":1}]"#, "[[1]]"] {
            assert!(serde_json::from_str::<Vec<Value>>(bad).is_err(), "{bad}");
        }
    }
}
