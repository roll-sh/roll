//! Plain JSON: one statement, or several as one transaction (docs/sqlite/http-api.md, "Query" and "SQL values").

use crate::{BASE64, Config, Refused, S, Usage};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use sqlite_worker::{Answer, Bounds, Column, Conn, Db, Error, SqlError, Value};
use std::sync::Arc;
use std::time::Instant;

/// The most statements in one request.
const STATEMENTS: usize = 100;

#[derive(Debug, Deserialize)]
pub struct Statement {
    pub sql: String,
    #[serde(default)]
    pub params: Params,
}

#[derive(Debug, Default)]
pub struct Params(Vec<Value>, Vec<(String, Value)>);

/// What a request asks for.
#[derive(Debug)]
pub struct Query {
    pub statements: Vec<Statement>,
    /// All of them or none.
    pub transaction: bool,
    pub read_only: bool,
}

impl Query {
    pub fn parse(body: &[u8]) -> Result<Self, Refused> {
        #[derive(Deserialize)]
        struct Raw {
            sql: Option<String>,
            #[serde(default)]
            params: Params,
            statements: Option<Vec<Statement>>,
            #[serde(default)]
            read_only: bool,
        }
        let raw: Raw = serde_json::from_slice(body).map_err(|e| Refused::invalid(format!("the body can't be read: {e}")))?;
        let (statements, transaction) = match (raw.sql, raw.statements) {
            (Some(sql), None) => (vec![Statement { sql, params: raw.params }], false),
            (None, Some(s)) if (1..=STATEMENTS).contains(&s.len()) => (s, true),
            (None, Some(_)) => return Err(Refused::invalid(format!("statements: 1 to {STATEMENTS} of them"))),
            _ => return Err(Refused::invalid("either sql or statements is needed")),
        };
        Ok(Query { statements, transaction, read_only: raw.read_only })
    }
}

impl<'de> Deserialize<'de> for Params {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Null => Ok(Params::default()),
            serde_json::Value::Array(all) => Ok(Params(all.into_iter().map(value).collect::<Result<_, _>>().map_err(D::Error::custom)?, vec![])),
            serde_json::Value::Object(all) => {
                let named = all.into_iter().map(|(k, v)| Ok((k, value(v)?))).collect::<Result<_, String>>().map_err(D::Error::custom)?;
                Ok(Params(vec![], named))
            }
            _ => Err(D::Error::custom("params is a list, or an object of names")),
        }
    }
}

/// A parameter: a JSON value, or an object that says what JSON can't.
fn value(v: serde_json::Value) -> Result<Value, String> {
    use serde_json::Value as J;
    Ok(match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Integer(b as i64),
        J::String(s) => Value::Text(s),
        J::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(n), _) => Value::Integer(n),
            (None, _) if n.is_u64() => return Err(format!("{n} is larger than a 64-bit integer")),
            (None, Some(n)) => Value::Real(n),
            _ => return Err("a number can't be read".into()),
        },
        J::Object(o) => match o.iter().next().map(|(k, v)| (k.as_str(), v.as_str(), o.len())) {
            Some(("integer", Some(n), 1)) => Value::Integer(n.parse().map_err(|_| format!("{n} isn't a 64-bit integer"))?),
            Some(("real", Some(n), 1)) => Value::Real(match n {
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                n => n.parse().map_err(|_| format!("{n} isn't a number"))?,
            }),
            Some(("blob", Some(b), 1)) => Value::Blob(BASE64.decode(b).map_err(|_| "a blob isn't base64")?),
            _ => return Err("an object as a value is {\"integer\": \"…\"}, {\"real\": \"inf\"} or {\"blob\": \"<base64>\"}; give JSON as text".into()),
        },
        J::Array(_) => return Err("a list isn't a value; give JSON as text".into()),
    })
}

/// A value of an answer, exactly.
struct Out<'a>(&'a Value);

impl Serialize for Out<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // (What every JSON reader keeps exact.)
        const SAFE: u64 = 1 << 53;
        match self.0 {
            Value::Null => s.serialize_unit(),
            Value::Integer(n) if n.unsigned_abs() <= SAFE => s.serialize_i64(*n),
            Value::Integer(n) => json!({ "integer": n.to_string() }).serialize(s),
            Value::Real(n) if n.is_infinite() => json!({ "real": if *n > 0.0 { "inf" } else { "-inf" } }).serialize(s),
            Value::Real(n) => s.serialize_f64(*n),
            Value::Text(t) => s.serialize_str(t),
            Value::Blob(b) => json!({ "blob": BASE64.encode(b) }).serialize(s),
        }
    }
}

struct Rows<'a>(&'a [Vec<Value>]);

impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Row<'a>(&'a [Value]);
        impl Serialize for Row<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_seq(self.0.iter().map(Out))
            }
        }
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for r in self.0 {
            seq.serialize_element(&Row(r))?;
        }
        seq.end()
    }
}

/// `QueryAnswer` of the contract.
#[derive(Debug)]
pub struct QueryAnswer {
    pub results: Vec<Answer>,
    pub ms: f64,
}

impl QueryAnswer {
    pub fn usage(&self) -> Usage {
        self.results.iter().fold(Usage::default(), |u, a| Usage { queries: u.queries + 1, rows_read: u.rows_read + a.ran.rows_read, rows_written: u.rows_written + a.ran.rows_written })
    }
}

impl Serialize for QueryAnswer {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Whole<'a> {
            results: Vec<One<'a>>,
            ms: f64,
        }
        #[derive(Serialize)]
        struct One<'a> {
            columns: Vec<Name<'a>>,
            rows: Rows<'a>,
            truncated: bool,
            rows_read: u64,
            rows_written: u64,
            changes: u64,
            last_insert_rowid: Option<String>,
        }
        #[derive(Serialize)]
        struct Name<'a> {
            name: &'a str,
            r#type: &'a Option<String>,
        }
        fn one(a: &Answer) -> One<'_> {
            One {
                columns: a.columns.iter().map(|Column { name, decltype }| Name { name, r#type: decltype }).collect(),
                rows: Rows(&a.rows),
                truncated: a.ran.truncated,
                rows_read: a.ran.rows_read,
                rows_written: a.ran.rows_written,
                changes: a.ran.changes,
                last_insert_rowid: (a.ran.rows_written > 0).then(|| a.ran.last_insert_rowid.to_string()),
            }
        }
        Whole { results: self.results.iter().map(one).collect(), ms: self.ms }.serialize(s)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// SQLite refused a statement (`SqlError` of the contract).
    #[error("{error}")]
    Sql { error: SqlError, statement: usize },
    #[error(transparent)]
    Refused(#[from] Refused),
}

impl IntoResponse for QueryError {
    fn into_response(self) -> Response {
        match self {
            QueryError::Sql { error, statement } => {
                (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": error.message, "code": "sql", "sqlite_code": sqlite_worker::code_name(error.code), "statement": statement }))).into_response()
            }
            QueryError::Refused(e) => e.into_response(),
        }
    }
}

/// Run a query on a connection of its own. What it answers is stored.
pub async fn query(db: &Arc<Db>, q: Query, cfg: &Config) -> Result<QueryAnswer, QueryError> {
    let start = Instant::now();
    let last = q.statements.len() - 1;
    let at = |statement: usize| {
        move |e: Error| match e {
            Error::Sql(error) => QueryError::Sql { error, statement },
            e => QueryError::Refused(e.into()),
        }
    };
    let mut c = db.connect().await.map_err(at(0))?;
    let mut room = cfg.answer_bytes as u64;
    let until = start + cfg.statement_time;
    let bounds = |room| Bounds { read_only: q.read_only, time_ms: until.saturating_duration_since(Instant::now()).as_millis() as u64, answer_bytes: room, truncate: true };
    let plain = |sql: &str| sqlite_worker::Statement::new(sql, vec![]);
    if q.transaction {
        // (One that writes takes its turn now, before it has read what another may change.)
        c.execute(plain(if q.read_only { "BEGIN" } else { "BEGIN IMMEDIATE" }), bounds(room)).await.map_err(at(0))?;
    }
    let mut results = vec![];
    for (i, s) in q.statements.into_iter().enumerate() {
        let Params(args, named) = s.params;
        let a = c.execute(sqlite_worker::Statement { sql: s.sql, args, named, want_rows: true }, bounds(room)).await.map_err(at(i))?;
        if c.state().autocommit == q.transaction {
            let says = if q.transaction { "the statements are one transaction already: leave BEGIN, COMMIT and ROLLBACK out" } else { "a transaction doesn't outlive its request: send its statements together, as {\"statements\": […]}" };
            return Err(Refused::invalid(says).into());
        }
        room -= room.min(a.rows.iter().flatten().map(|v| v.size() as u64).sum());
        results.push(a);
    }
    if q.transaction {
        c.execute(plain("COMMIT"), bounds(room)).await.map_err(at(last))?;
    }
    settle(&c).await?;
    Ok(QueryAnswer { results, ms: (start.elapsed().as_secs_f64() * 1e6).round() / 1e3 })
}

async fn settle(c: &Conn) -> Result<(), Refused> {
    c.settle().await.map_err(Refused::from)
}

pub(crate) async fn route(State(s): S, headers: HeaderMap, body: Body) -> Response {
    let run = async {
        let (caller, _place) = s.admit(&headers).await?;
        let mut q = Query::parse(&s.body(body).await?)?;
        q.read_only |= caller.read_only;
        let a = query(&caller.database.open().await?, q, &s.cfg).await?;
        caller.database.used(a.usage());
        Ok::<_, QueryError>(a)
    };
    match run.await {
        Ok(a) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(a)).into_response(),
        Err(e) => e.into_response(),
    }
}
