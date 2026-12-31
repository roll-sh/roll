//! SQL as `query` takes it, and the values it takes and answers (docs/sqlite/http-api.md and
//! docs/mysql/http-api.md, "SQL values").

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use axum::body::Bytes;
use serde::de::{Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use serde_json::value::RawValue;
use std::fmt;
use crate::{Error, Result};

pub const MAX_STATEMENTS: usize = 100;
/// The `?`s that one of MySQL's prepared statements may have.
pub const MAX_VALUES: usize = 65_535;
/// The characters of a database's name in MySQL.
const MAX_NAME: usize = 64;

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
        // (Straight from the text: nothing is built that isn't a value in the end.)
        struct Visit;
        fn bad<E: serde::de::Error>(what: &str) -> E {
            E::custom(format!("{A_VALUE}: {what}"))
        }
        impl<'de> Visitor<'de> for Visit {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(A_VALUE)
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
                Ok(Value::Integer(b.into()))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
                Ok(Value::Integer(n.into()))
            }
            fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
                Ok(Value::Integer(n.into()))
            }
            fn visit_f64<E>(self, n: f64) -> Result<Value, E> {
                Ok(Value::Real(n))
            }
            fn visit_str<E>(self, s: &str) -> Result<Value, E> {
                Ok(Value::Text(s.into()))
            }
            fn visit_string<E>(self, s: String) -> Result<Value, E> {
                Ok(Value::Text(s))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let Some((kind, v)) = a.next_entry::<String, String>()? else { return Err(bad("an object of another kind")) };
                let value = match (kind.as_str(), v.as_str()) {
                    ("integer", i) => Value::Integer(i.parse().map_err(|_| bad("not an integer"))?),
                    ("real", "inf") => Value::Real(f64::INFINITY),
                    ("real", "-inf") => Value::Real(f64::NEG_INFINITY),
                    ("blob", b) => Value::Blob(BASE64.decode(b).map_err(|_| bad("not base64"))?),
                    _ => return Err(bad("an object of another kind")),
                };
                if a.next_key::<IgnoredAny>()?.is_some() {
                    return Err(bad("an object of another kind"));
                }
                Ok(value)
            }
        }
        d.deserialize_any(Visit)
    }
}

const A_VALUE: &str = "a value is null, a number, a string, true, false, {\"integer\": \"…\"}, {\"real\": \"inf\"} or {\"blob\": \"<base64>\"}";

/// The values for a statement's `?`s.
#[derive(Clone, Debug)]
pub enum Params {
    /// Of roll's own.
    Values(Vec<Value>),
    Sent(Sent),
}

impl Default for Params {
    fn default() -> Self {
        Params::Values(Vec::new())
    }
}

/// Values as a client sent them. All of them were read once, and none is kept: a few bytes become many times as many, so they
/// are made when their statement's turn comes.
#[derive(Clone, Debug)]
pub struct Sent {
    json: Bytes,
    pub count: usize,
    /// What their texts and bytes take together.
    pub texts: usize,
}

impl Sent {
    fn new(json: Bytes) -> Result<Self> {
        let (mut count, mut texts) = (0, 0);
        let mut look = |v: Value| {
            count += 1;
            if count > MAX_VALUES {
                return Err(format!("at most {MAX_VALUES} values for a statement"));
            }
            texts += match v {
                Value::Text(t) => t.len(),
                Value::Blob(b) => b.len(),
                _ => 0,
            };
            Ok(())
        };
        if json.first() != Some(&b'[') {
            return Err(Error::Invalid("params: a list, one value for each ? of the statement".into()));
        }
        each(&json, &mut look).map_err(|e| Error::Invalid(format!("params: {e}")))?;
        Ok(Self { json, count, texts })
    }

    /// One after the other.
    pub fn each(&self, mut to: impl FnMut(Value)) {
        // (They were all read before.)
        let read = each(&self.json, &mut |v| {
            to(v);
            Ok(())
        });
        debug_assert!(read.is_ok());
    }
}

/// `raw`, if it begins as `what` does. (What serde says of something of another kind repeats all of it.)
fn of_kind<'a, T: Deserialize<'a>>(raw: &'a RawValue, begins: &[u8], what: &str) -> Result<T> {
    if !raw.get().bytes().next().is_some_and(|b| begins.contains(&b)) {
        return Err(Error::Invalid(what.into()));
    }
    serde_json::from_str(raw.get()).map_err(|e| Error::Invalid(format!("{what}: {e}")))
}

/// The statements of a body: never more of them than there may be.
struct Few<'a>(Vec<&'a RawValue>);

impl<'de: 'a, 'a> Deserialize<'de> for Few<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> Visitor<'de> for Visit {
            type Value = Vec<&'de RawValue>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a list of statements")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut all = Vec::new();
                while let Some(s) = a.next_element()? {
                    all.push(s);
                    if all.len() > MAX_STATEMENTS {
                        break;
                    }
                }
                match all.len() {
                    1..=MAX_STATEMENTS => Ok(all),
                    _ => Err(A::Error::custom(format!("1 to {MAX_STATEMENTS} of them"))),
                }
            }
        }
        d.deserialize_seq(Visit).map(Few)
    }
}

fn each(json: &[u8], to: &mut dyn FnMut(Value) -> Result<(), String>) -> serde_json::Result<()> {
    struct Each<'a>(&'a mut dyn FnMut(Value) -> Result<(), String>);
    impl<'de> Visitor<'de> for Each<'_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list, one value for each ? of the statement")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<(), A::Error> {
            while let Some(v) = a.next_element()? {
                (self.0)(v).map_err(A::Error::custom)?;
            }
            Ok(())
        }
    }
    serde_json::Deserializer::from_slice(json).deserialize_any(Each(to))
}

#[derive(Clone, Debug)]
pub struct Statement {
    pub sql: String,
    pub params: Params,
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

impl Query {
    /// Statements of roll's own, that only read.
    pub fn reading(statements: Vec<Statement>) -> Self {
        Self { statements, read_only: true, accounts: false, schema: None, own: false }
    }

    /// The body of `query`: one statement, or several. While it's read it takes no more than [`Query::reading_takes`].
    pub fn read(body: &Bytes) -> Result<Self> {
        #[derive(Deserialize)]
        struct One<'a> {
            #[serde(borrow)]
            sql: Option<&'a RawValue>,
            #[serde(borrow)]
            params: Option<&'a RawValue>,
        }
        #[derive(Deserialize)]
        struct Raw<'a> {
            #[serde(borrow)]
            sql: Option<&'a RawValue>,
            #[serde(borrow)]
            params: Option<&'a RawValue>,
            #[serde(borrow)]
            statements: Option<&'a RawValue>,
            #[serde(borrow)]
            read_only: Option<&'a RawValue>,
            #[serde(borrow)]
            schema: Option<&'a RawValue>,
        }
        const STATEMENT: &str = "a statement is an object of sql and params";
        if !body.is_empty() && body.trim_ascii_start().first() != Some(&b'{') {
            return Err(Error::Invalid("the request's body is a JSON object".into()));
        }
        let raw: Raw = serde_json::from_slice(if body.is_empty() { b"{}" } else { body }).map_err(|e| Error::Invalid(format!("the request's body: {e}")))?;
        let all = match (raw.sql, raw.statements) {
            (Some(_), None) => vec![One { sql: raw.sql, params: raw.params }],
            (None, Some(s)) => {
                let Few(s) = of_kind(s, b"[", "statements: a list")?;
                s.into_iter().map(|s| of_kind(s, b"{", STATEMENT)).collect::<Result<_>>()?
            }
            _ => return Err(Error::Invalid("give either sql or statements".into())),
        };
        let statement = |One { sql, params }: One| {
            let sql = of_kind(sql.ok_or_else(|| Error::Invalid(STATEMENT.into()))?, b"\"", "sql: a string")?;
            let params = params.map(|p| Sent::new(body.slice_ref(p.get().as_bytes()))).transpose()?;
            Ok(Statement { sql, params: params.filter(|p| p.count > 0).map_or_else(Params::default, Params::Sent) })
        };
        let read_only = raw.read_only.map_or(Ok(false), |r| of_kind(r, b"tf", "read_only: true or false"))?;
        let schema: Option<String> = raw.schema.map(|s| of_kind(s, b"\"", "schema: a string")).transpose()?;
        if schema.as_ref().is_some_and(|s| s.chars().count() > MAX_NAME) {
            return Err(Error::Invalid(format!("schema: a name of at most {MAX_NAME} characters")));
        }
        let statements = all.into_iter().map(statement).collect::<Result<_>>()?;
        Ok(Query { statements, read_only, accounts: false, schema, own: false })
    }

    /// The body, its texts, and beside those what base64 stands for, and what a text with escapes is put together in, which grows
    /// to twice its size.
    pub fn reading_takes(body: &[u8]) -> usize {
        body.len() * if body.contains(&b'\\') { 5 } else { 3 }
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

    #[test]
    fn a_body_is_read_without_its_values() {
        let read = |body: &str| Query::read(&Bytes::copy_from_slice(body.as_bytes()));
        let q = read(r#"{"statements":[{"sql":"a\n"},{"sql":"b","params":[1,"xy",{"blob":"AP8="}]},{"sql":"c","params":[]}],"read_only":true}"#).unwrap();
        assert!(q.read_only && q.statements.iter().map(|s| s.sql.as_str()).eq(["a\n", "b", "c"]));
        assert!([0, 2].iter().all(|n| matches!(&q.statements[*n].params, Params::Values(v) if v.is_empty())));
        let Params::Sent(sent) = &q.statements[1].params else { panic!("{:?}", q.statements[1]) };
        let mut all = vec![];
        sent.each(|v| all.push(v));
        assert_eq!((sent.count, sent.texts, all), (3, 4, vec![Value::Integer(1), Value::Text("xy".into()), Value::Blob(vec![0, 255])]));
        let many = |n: usize| format!(r#"{{"sql":"x","params":[{}]}}"#, vec!["1"; n].join(","));
        assert!(read(&many(MAX_VALUES)).is_ok());
        let statements = |n: usize| format!(r#"{{"statements":[{}]}}"#, vec![r#"{"sql":"x"}"#; n].join(","));
        assert!(read(&statements(MAX_STATEMENTS)).is_ok());
        for bad in ["", "{}", r#"{"sql":"x","statements":[]}"#, r#"{"sql":"x","params":{"a":1}}"#, r#"{"sql":"x","params":[[1]]}"#, &many(MAX_VALUES + 1), &statements(0), &statements(MAX_STATEMENTS + 1)] {
            assert!(matches!(read(bad), Err(Error::Invalid(_))), "{bad:.60}");
        }
        // Nor is what's wrong repeated at any length.
        let long = format!("\"{}\"", "x".repeat(100_000));
        for bad in ["L", r#"{"sql":[L]}"#, r#"{"sql":"x","params":L}"#, r#"{"sql":"x","params":[{"integer":L}]}"#, r#"{"sql":"x","params":[{L:L}]}"#, r#"{"sql":"x","params":[{"blob":[L]}]}"#, r#"{"statements":L}"#, r#"{"statements":[L]}"#, r#"{"statements":[{"sql":{"a":L}}]}"#, r#"{"sql":"x","read_only":L}"#, r#"{"sql":"x","schema":L}"#, r#"{"sql":"x","schema":[L]}"#, r#"{L:1}"#] {
            let Err(Error::Invalid(why)) = read(&bad.replace('L', &long)) else { panic!("{bad}") };
            assert!(why.len() < 300, "{bad}: {why:.300}");
        }
    }
}
