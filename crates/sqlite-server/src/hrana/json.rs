//! Hrana in JSON.

use super::{BatchIn, Request, Response, Stmt, StmtResult};
use crate::BASE64;
use crate::room::{self, Counted};
use crate::stream::{Condition, Entry, Failure};
use base64::Engine;
use serde::{Deserialize, Deserializer, de::Error as _};
use sqlite_worker::{Column, Value};

/// libSQL's own server leaves the padding out, and some clients read nothing else.
const UNPADDED: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD_NO_PAD;

/// A value from a client.
#[derive(Debug)]
pub struct In(pub Value);

/// What `value` can be: the kinds of JSON that aren't made of others.
enum Scalar {
    Text(String),
    Integer(i64),
    Real(f64),
    /// No integer of 64 bits.
    Large,
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl serde::de::Visitor<'_> for Visit {
            type Value = Scalar;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a text or a number")
            }
            fn visit_str<E>(self, v: &str) -> Result<Scalar, E> {
                Ok(Scalar::Text(v.into()))
            }
            fn visit_string<E>(self, v: String) -> Result<Scalar, E> {
                Ok(Scalar::Text(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Scalar, E> {
                Ok(Scalar::Integer(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Scalar, E> {
                Ok(v.try_into().map_or(Scalar::Large, Scalar::Integer))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Scalar, E> {
                Ok(Scalar::Real(v))
            }
        }
        d.deserialize_any(Visit)
    }
}

impl<'de> Deserialize<'de> for In {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // (Never by serde's tagged enums: those build a tree of whatever is sent before they look at it.)
        #[derive(Deserialize)]
        struct Tagged {
            r#type: String,
            value: Option<Scalar>,
            base64: Option<String>,
        }
        room::take::<Value>().map_err(D::Error::custom)?;
        let t = Tagged::deserialize(d)?;
        let value = match (t.r#type.as_str(), t.value, t.base64) {
            ("null", ..) => Value::Null,
            ("integer", Some(Scalar::Integer(n)), _) => Value::Integer(n),
            ("integer", Some(Scalar::Text(n)), _) if let Ok(n) = n.parse() => Value::Integer(n),
            ("integer", Some(_), _) => return Err(D::Error::custom("an integer isn't one of 64 bits")),
            ("float", Some(Scalar::Real(n)), _) => Value::Real(n),
            ("float", Some(Scalar::Integer(n)), _) => Value::Real(n as f64),
            ("text", Some(Scalar::Text(s)), _) => Value::Text(s),
            ("blob", _, Some(b)) => Value::Blob(BASE64.decode(b).map_err(|_| D::Error::custom("a blob isn't base64"))?),
            (kind, ..) => return Err(D::Error::custom(format!("a value of the type {kind:.20} isn't whole, or there is no such type"))),
        };
        Ok(In(value))
    }
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Tagged {
            r#type: String,
            step: Option<u32>,
            cond: Option<Box<Condition>>,
            conds: Option<Vec<Counted<Condition>>>,
        }
        let t = Tagged::deserialize(d)?;
        let all = |conds: Vec<Counted<Condition>>| conds.into_iter().map(|c| c.0).collect();
        Ok(match (t.r#type.as_str(), t.step, t.cond, t.conds) {
            ("ok", Some(step), ..) => Condition::Ok { step },
            ("error", Some(step), ..) => Condition::Error { step },
            ("not", _, Some(cond), _) => Condition::Not { cond },
            ("and", .., Some(conds)) => Condition::And { conds: all(conds) },
            ("or", .., Some(conds)) => Condition::Or { conds: all(conds) },
            ("is_autocommit", ..) => Condition::IsAutocommit {},
            _ => return Err(D::Error::custom("a condition isn't whole, or there is no such type")),
        })
    }
}

/// A request, with the fields of all their types.
#[derive(Deserialize)]
struct Any {
    r#type: String,
    stream_id: Option<i32>,
    cursor_id: Option<i32>,
    max_count: Option<u32>,
    stmt: Option<Stmt>,
    batch: Option<BatchIn>,
    #[serde(default, deserialize_with = "super::sql")]
    sql: Option<super::Sql>,
    sql_id: Option<i32>,
}

fn need<T>(field: Option<T>, name: &str) -> Result<T, String> {
    field.ok_or_else(|| format!("a request has no {name}"))
}

impl Any {
    /// One for a stream; `close`: how the way it came calls closing it.
    fn request(self, close: &str) -> Result<Request, String> {
        let Any { sql, sql_id, .. } = self;
        Ok(match self.r#type.as_str() {
            "execute" => Request::Execute(need(self.stmt, "stmt")?),
            "batch" => Request::Batch(need(self.batch, "batch")?),
            "sequence" => Request::Sequence { sql, sql_id },
            "describe" => Request::Describe { sql, sql_id },
            "store_sql" => Request::StoreSql { sql_id: need(sql_id, "sql_id")?, sql: need(sql, "sql")? },
            "close_sql" => Request::CloseSql { sql_id: need(sql_id, "sql_id")? },
            "get_autocommit" => Request::GetAutocommit,
            t if t == close => Request::Close,
            t => return Err(format!("there is no request of the type {t:.40}")),
        })
    }
}

pub fn pipeline(body: &[u8]) -> Result<(Option<String>, Vec<Request>), String> {
    #[derive(Deserialize)]
    struct Body {
        baton: Option<String>,
        requests: Vec<Counted<Any>>,
    }
    let b: Body = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok((b.baton, b.requests.into_iter().map(|r| r.0.request("close")).collect::<Result<_, _>>()?))
}

pub fn cursor(body: &[u8]) -> Result<(Option<String>, BatchIn), String> {
    #[derive(Deserialize)]
    struct Body {
        baton: Option<String>,
        batch: BatchIn,
    }
    let b: Body = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok((b.baton, b.batch))
}

/// Which request a client's message on a WebSocket is, whatever it asks for.
pub fn request_id(body: &[u8]) -> Option<i32> {
    #[derive(Deserialize)]
    struct Client {
        request_id: i32,
    }
    serde_json::from_slice::<Client>(body).ok().map(|c| c.request_id)
}

/// A client's message on a WebSocket.
pub fn message(body: &[u8]) -> Result<super::ws::Message, String> {
    use super::ws::{Job, Message};
    #[derive(Deserialize)]
    struct Client {
        r#type: String,
        jwt: Option<String>,
        request_id: Option<i32>,
        request: Option<Any>,
    }
    let c: Client = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    match c.r#type.as_str() {
        "hello" => return Ok(Message::Hello { token: c.jwt }),
        "request" => {}
        t => return Err(format!("there is no message of the type {t:.40}")),
    }
    let (request_id, r) = (need(c.request_id, "request_id")?, need(c.request, "request")?);
    let (stream, cursor) = (r.stream_id, r.cursor_id);
    let (stream, cursor) = (|| need(stream, "stream_id"), || need(cursor, "cursor_id"));
    let job = match r.r#type.as_str() {
        "open_stream" => Job::OpenStream { stream_id: stream()? },
        "open_cursor" => Job::OpenCursor { stream_id: stream()?, cursor_id: cursor()?, batch: need(r.batch, "batch")? },
        "close_cursor" => Job::CloseCursor { cursor_id: cursor()? },
        "fetch_cursor" => Job::FetchCursor { cursor_id: cursor()?, max_count: need(r.max_count, "max_count")? },
        _ => match r.request("close_stream")? {
            Request::Close => Job::CloseStream { stream_id: stream()? },
            Request::StoreSql { sql_id, sql } => Job::StoreSql { sql_id, sql },
            Request::CloseSql { sql_id } => Job::CloseSql { sql_id },
            request => Job::Stream { stream_id: stream()?, request },
        },
    };
    Ok(Message::Request { request_id, job })
}

fn put(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
}

/// A string, a number or null.
fn json(out: &mut Vec<u8>, v: &(impl serde::Serialize + ?Sized)) {
    serde_json::to_writer(out, v).expect("into memory");
}

fn list<T>(out: &mut Vec<u8>, items: impl IntoIterator<Item = T>, mut each: impl FnMut(&mut Vec<u8>, T)) {
    out.push(b'[');
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        each(out, item);
    }
    out.push(b']');
}

fn value(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => put(out, r#"{"type":"null"}"#),
        Value::Integer(n) => put(out, &format!(r#"{{"type":"integer","value":"{n}"}}"#)),
        // (JSON has no infinity, but a number too large for a double is read as one.)
        Value::Real(n) if n.is_infinite() => put(out, &format!(r#"{{"type":"float","value":{}1e999}}"#, if *n < 0.0 { "-" } else { "" })),
        Value::Real(n) => {
            put(out, r#"{"type":"float","value":"#);
            json(out, n);
            out.push(b'}');
        }
        Value::Text(s) => {
            put(out, r#"{"type":"text","value":"#);
            json(out, s);
            out.push(b'}');
        }
        Value::Blob(b) => {
            put(out, r#"{"type":"blob","base64":""#);
            put(out, &UNPADDED.encode(b));
            put(out, r#""}"#);
        }
    }
}

fn columns(out: &mut Vec<u8>, columns: &[Column]) {
    list(out, columns, |out, c| {
        put(out, r#"{"name":"#);
        json(out, &c.name);
        put(out, r#","decltype":"#);
        json(out, &c.decltype);
        out.push(b'}');
    });
}

pub fn error(out: &mut Vec<u8>, e: &Failure) {
    put(out, r#"{"message":"#);
    json(out, &e.message);
    put(out, r#","code":"#);
    json(out, e.code);
    if let Some(extended) = e.extended {
        put(out, r#","extended_code":"#);
        json(out, extended);
    }
    out.push(b'}');
}

fn result(out: &mut Vec<u8>, r: &StmtResult) {
    put(out, r#"{"cols":"#);
    columns(out, &r.columns);
    put(out, r#","rows":"#);
    list(out, &r.rows, |out, row| list(out, row, value));
    put(
        out,
        &format!(
            r#","affected_row_count":{},"last_insert_rowid":"{}","replication_index":null,"rows_read":{},"rows_written":{},"query_duration_ms":{:.3}}}"#,
            r.ran.changes, r.ran.last_insert_rowid, r.ran.rows_read, r.ran.rows_written, r.ms
        ),
    );
}

/// `name`: how the way it came calls closing a stream.
pub fn response(out: &mut Vec<u8>, r: &Response, close: &str) {
    match r {
        Response::Execute(r) => {
            put(out, r#"{"type":"execute","result":"#);
            result(out, r);
        }
        Response::Batch(steps) => {
            put(out, r#"{"type":"batch","result":{"step_results":"#);
            list(out, steps, |out, s| match s {
                Some(Ok(r)) => result(out, r),
                _ => put(out, "null"),
            });
            put(out, r#","step_errors":"#);
            list(out, steps, |out, s| match s {
                Some(Err(e)) => error(out, e),
                _ => put(out, "null"),
            });
            out.push(b'}');
        }
        Response::Sequence => put(out, r#"{"type":"sequence""#),
        Response::Describe(d) => {
            put(out, r#"{"type":"describe","result":{"params":"#);
            list(out, &d.params, |out, p| {
                put(out, r#"{"name":"#);
                json(out, p);
                out.push(b'}');
            });
            put(out, r#","cols":"#);
            columns(out, &d.columns);
            put(out, &format!(r#","is_explain":{},"is_readonly":{}}}"#, d.is_explain, d.is_readonly));
        }
        Response::StoreSql => put(out, r#"{"type":"store_sql""#),
        Response::CloseSql => put(out, r#"{"type":"close_sql""#),
        Response::GetAutocommit(is) => put(out, &format!(r#"{{"type":"get_autocommit","is_autocommit":{is}"#)),
        Response::Close => put(out, &format!(r#"{{"type":"{close}""#)),
    }
    out.push(b'}');
}

/// The answer to a pipeline, one result after the other.
pub fn begin_results(out: &mut Vec<u8>) {
    put(out, r#"{"results":["#);
}

pub fn put_result(out: &mut Vec<u8>, first: bool, r: &Result<Response, Failure>) {
    if !first {
        out.push(b',');
    }
    match r {
        Ok(r) => {
            put(out, r#"{"type":"ok","response":"#);
            response(out, r, "close");
        }
        Err(e) => {
            put(out, r#"{"type":"error","error":"#);
            error(out, e);
        }
    }
    out.push(b'}');
}

pub fn end_results(out: &mut Vec<u8>, baton: Option<&str>) {
    put(out, r#"],"baton":"#);
    json(out, &baton);
    put(out, r#","base_url":null}"#);
}

pub fn cursor_head(baton: Option<&str>) -> Vec<u8> {
    let mut out = vec![];
    put(&mut out, r#"{"baton":"#);
    json(&mut out, &baton);
    put(&mut out, ",\"base_url\":null}\n");
    out
}

pub fn entry(out: &mut Vec<u8>, e: &Entry) {
    match e {
        Entry::Begin { step, columns: c, .. } => {
            put(out, &format!(r#"{{"type":"step_begin","step":{step},"cols":"#));
            columns(out, c);
        }
        Entry::Row(row, _) => {
            put(out, r#"{"type":"row","row":"#);
            list(out, row, value);
        }
        Entry::End(ran) => put(
            out,
            &format!(r#"{{"type":"step_end","affected_row_count":{},"last_insert_rowid":"{}","rows_read":{},"rows_written":{}"#, ran.changes, ran.last_insert_rowid, ran.rows_read, ran.rows_written),
        ),
        Entry::StepError { step, error: e } => {
            put(out, &format!(r#"{{"type":"step_error","step":{step},"error":"#));
            error(out, e);
        }
        Entry::Error(e) => {
            put(out, r#"{"type":"error","error":"#);
            error(out, e);
        }
    }
    out.push(b'}');
}

/// What a WebSocket's client is told.
pub fn server(m: &super::ws::Answer) -> Vec<u8> {
    use super::ws::{Answer, Reply};
    let mut out = vec![];
    match m {
        Answer::Hello(Ok(())) => put(&mut out, r#"{"type":"hello_ok""#),
        Answer::Hello(Err(e)) => {
            put(&mut out, r#"{"type":"hello_error","error":"#);
            error(&mut out, e);
        }
        Answer::Response(id, Ok(r)) => {
            put(&mut out, &format!(r#"{{"type":"response_ok","request_id":{id},"response":"#));
            match r {
                Reply::OpenStream => put(&mut out, r#"{"type":"open_stream"}"#),
                Reply::OpenCursor => put(&mut out, r#"{"type":"open_cursor"}"#),
                Reply::CloseCursor => put(&mut out, r#"{"type":"close_cursor"}"#),
                Reply::FetchCursor { entries, done } => {
                    put(&mut out, r#"{"type":"fetch_cursor","entries":"#);
                    list(&mut out, entries, entry);
                    put(&mut out, &format!(r#","done":{done}}}"#));
                }
                Reply::Stream(r) => response(&mut out, r, "close_stream"),
            }
        }
        Answer::Response(id, Err(e)) => {
            put(&mut out, &format!(r#"{{"type":"response_error","request_id":{id},"error":"#));
            error(&mut out, e);
        }
    }
    out.push(b'}');
    out
}
