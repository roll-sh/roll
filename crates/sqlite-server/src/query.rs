//! Plain JSON: one statement, or several as one transaction (docs/sqlite/http-api.md, "Query" and "SQL values").

use crate::room::{self, Counted};
use crate::split::Splitter;
use crate::stream::both;
use crate::{BASE64, Config, Door, Refused, S, Server, out};
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use serde_json::value::RawValue;
use sqlite_worker::{Answer, Bounds, Column, Conn, Db, Error, Hold, SqlError, Value, Who};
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
        Ok(room::within(None, || Self::read(body))?.0)
    }

    fn read(body: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Raw {
            sql: Option<String>,
            #[serde(default)]
            params: Params,
            statements: Option<Vec<Counted<Statement>>>,
            #[serde(default)]
            read_only: bool,
        }
        let raw: Raw = serde_json::from_slice(body).map_err(|e| e.to_string())?;
        let (statements, transaction) = match (raw.sql, raw.statements) {
            (Some(sql), None) => (vec![Statement { sql, params: raw.params }], false),
            (None, Some(s)) if (1..=STATEMENTS).contains(&s.len()) => (s.into_iter().map(|s| s.0).collect(), true),
            (None, Some(_)) => return Err(format!("statements: 1 to {STATEMENTS} of them")),
            _ => return Err("either sql or statements is needed".into()),
        };
        Ok(Query { statements, transaction, read_only: raw.read_only })
    }
}

impl<'de> Deserialize<'de> for Params {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, SeqAccess, Visitor};
        // (Each value is read from its own text: nothing is built that isn't a value in the end, and a number is what it says.)
        struct Visit;
        impl<'de> Visitor<'de> for Visit {
            type Value = Params;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a list of values, or an object of names and values")
            }
            fn visit_unit<E>(self) -> Result<Params, E> {
                Ok(Params::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Params, A::Error> {
                let mut all = vec![];
                while let Some(v) = a.next_element::<&RawValue>()? {
                    room::take::<Value>().map_err(A::Error::custom)?;
                    all.push(value(v.get()).map_err(A::Error::custom)?);
                }
                Ok(Params(all, vec![]))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Params, A::Error> {
                let mut all = vec![];
                while let Some((k, v)) = a.next_entry::<String, &RawValue>()? {
                    room::take::<(String, Value)>().map_err(A::Error::custom)?;
                    all.push((k, value(v.get()).map_err(A::Error::custom)?));
                }
                Ok(Params(vec![], all))
            }
        }
        d.deserialize_any(Visit)
    }
}

/// A parameter from its JSON: a value, or an object that says what JSON can't.
fn value(json: &str) -> Result<Value, String> {
    /// `{"integer": "…"}`, and never more than one of them.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Typed {
        integer: Option<String>,
        real: Option<String>,
        blob: Option<String>,
    }
    let typed = "an object as a value is {\"integer\": \"…\"}, {\"real\": \"inf\"} or {\"blob\": \"<base64>\"}; give JSON as text";
    Ok(match json.as_bytes()[0] {
        b'n' => Value::Null,
        b't' => Value::Integer(1),
        b'f' => Value::Integer(0),
        b'"' => Value::Text(serde_json::from_str(json).map_err(|e| e.to_string())?),
        b'[' => return Err("a list isn't a value; give JSON as text".into()),
        b'{' => match serde_json::from_str(json).map_err(|_| typed)? {
            Typed { integer: Some(n), real: None, blob: None } => Value::Integer(n.parse().map_err(|_| format!("{n:.40} isn't an integer of 64 bits"))?),
            Typed { integer: None, real: Some(n), blob: None } => Value::Real(match n.as_str() {
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                n => n.parse().map_err(|_| format!("{n:.40} isn't a number"))?,
            }),
            Typed { integer: None, real: None, blob: Some(b) } => Value::Blob(BASE64.decode(b).map_err(|_| "a blob isn't base64")?),
            _ => return Err(typed.into()),
        },
        // (Digits alone are an integer, or nothing that SQLite has. Never one that was rounded.)
        _ if json.contains(['.', 'e', 'E']) => Value::Real(json.parse().map_err(|_| "a number can't be read")?),
        _ => Value::Integer(json.parse().map_err(|_| format!("{json:.40} isn't an integer of 64 bits: give a larger number as a real, with a point"))?),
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

impl IntoResponse for QueryAnswer {
    /// (What counts its rows goes on counting them until the client has them.)
    fn into_response(self) -> Response {
        self.with(())
    }
}

impl QueryAnswer {
    /// The same, with something else that is kept as long.
    fn with(mut self, kept: impl Send + 'static) -> Response {
        let held = self.results.iter_mut().fold(None, |all, a| both(all, a.hold.take()));
        let body = serde_json::to_vec(&self).expect("into memory");
        out::whole([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], body, (held, kept), Config::default().read_time)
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

/// Run a query on a connection of its own. What it answers is stored, SQLite's errors included: one may tell of a row that another
/// connection wrote just now.
pub async fn query(db: &Arc<Db>, q: Query, cfg: &Config) -> Result<QueryAnswer, QueryError> {
    let start = Instant::now();
    let mut c = db.connect().await.map_err(Refused::from)?;
    let answer = run(&mut c, q, cfg, start).await;
    if matches!(answer, Ok(_) | Err(QueryError::Sql { .. })) {
        c.settle().await.map_err(Refused::from)?;
    }
    Ok(QueryAnswer { results: answer?, ms: (start.elapsed().as_secs_f64() * 1e6).round() / 1e3 })
}

impl Server {
    /// A query's body that came in elsewhere on this node, read. What it becomes is counted until the hold goes.
    pub fn read_query(&self, who: &Who, body: &[u8]) -> Result<(Query, Option<Hold>), Refused> {
        let held = self.memory.take(who, body.len())?;
        room::within(Some(held), || Query::read(body))
    }
}

/// Whether SQL is one of the statements that make a transaction or keep what it did. (ROLLBACK keeps nothing.)
fn begins_or_commits(sql: &str) -> bool {
    let mut all = Splitter::new();
    all.push(sql);
    all.push("\n;");
    std::iter::from_fn(|| all.next()).any(|p| matches!(p.word.as_str(), "BEGIN" | "COMMIT" | "END"))
}

async fn run(c: &mut Conn, q: Query, cfg: &Config, start: Instant) -> Result<Vec<Answer>, QueryError> {
    let last = q.statements.len() - 1;
    let at = |statement: usize| {
        move |e: Error| match e {
            Error::Sql(error) => QueryError::Sql { error, statement },
            e => QueryError::Refused(e.into()),
        }
    };
    let own = || Refused::invalid("the statements are one transaction already: leave BEGIN, COMMIT and ROLLBACK out");
    if q.transaction && q.statements.iter().any(|s| begins_or_commits(&s.sql)) {
        return Err(own().into());
    }
    let mut room = (cfg.answer_bytes as u64).min(c.limits().answer_bytes);
    // (All of them together end later for others' turns by their time once more at most.)
    let (mut until, mut later) = (start + cfg.statement_time, cfg.statement_time);
    c.may_wait(later);
    let bounds = |until: Instant, room| Bounds { read_only: q.read_only, time_ms: until.saturating_duration_since(Instant::now()).as_millis() as u64, answer_bytes: room, truncate: true };
    let plain = |sql: &str| sqlite_worker::Statement::new(sql, vec![]);
    if q.transaction {
        // (One that writes takes its turn now, before it has read what another may change.)
        c.execute(plain(if q.read_only { "BEGIN" } else { "BEGIN IMMEDIATE" }), bounds(until, room)).await.map_err(at(0))?;
        let waited = c.waited();
        (until, later) = (until + waited, later.saturating_sub(waited));
        c.may_wait(later);
    }
    let mut results = vec![];
    for (i, s) in q.statements.into_iter().enumerate() {
        let Params(args, named) = s.params;
        let a = c.execute(sqlite_worker::Statement { sql: s.sql, args, named, want_rows: true }, bounds(until, room)).await.map_err(at(i))?;
        let waited = c.waited();
        (until, later) = (until + waited, later.saturating_sub(waited));
        c.may_wait(later);
        if c.state().autocommit == q.transaction {
            // (What isn't committed is rolled back with the connection.)
            return Err(match c.committed() {
                Some(_) => Refused::uncertain("a statement ended the transaction, and what came before it may be kept"),
                None if q.transaction => own(),
                None => Refused::invalid("a transaction doesn't outlive its request: send its statements together, as {\"statements\": […]}"),
            }
            .into());
        }
        room -= room.min(a.hold.as_ref().map_or(0, |h| h.size() as u64));
        results.push(a);
    }
    if q.transaction {
        c.execute(plain("COMMIT"), bounds(until, room)).await.map_err(at(last))?;
    }
    Ok(results)
}

pub(crate) async fn route(State(s): S, door: Door, body: Body) -> Response {
    let run = async {
        let (caller, place) = s.admit(&door).await?;
        let body = s.body(&door, &caller.who(), body).await?;
        let (mut q, _read) = s.read(body, Query::read)?;
        q.read_only |= caller.read_only;
        let db = caller.database.open().await?;
        Ok::<_, QueryError>(query(&db, q, &s.cfg).await?.with(place))
    };
    match run.await {
        Ok(a) => a,
        Err(e) => e.into_response(),
    }
}
