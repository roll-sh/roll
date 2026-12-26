//! Hrana in JSON.

use super::{BatchIn, Request, Response, Stmt, StmtResult};
use crate::BASE64;
use crate::stream::{Entry, Failure};
use base64::Engine;
use serde::{Deserialize, Deserializer, de::Error as _};
use sqlite_worker::{Column, Value};

/// libSQL's own server leaves the padding out, and some clients read nothing else.
const UNPADDED: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD_NO_PAD;

/// A value from a client.
#[derive(Debug)]
pub struct In(pub Value);

impl<'de> Deserialize<'de> for In {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "lowercase")]
        enum Tagged {
            Null {},
            Integer { value: Int },
            Float { value: f64 },
            Text { value: String },
            Blob { base64: String },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Int {
            Text(String),
            Number(i64),
        }
        Ok(In(match Tagged::deserialize(d)? {
            Tagged::Null {} => Value::Null,
            Tagged::Integer { value: Int::Number(n) } => Value::Integer(n),
            Tagged::Integer { value: Int::Text(s) } => Value::Integer(s.parse().map_err(|_| D::Error::custom("an integer isn't one of 64 bits"))?),
            Tagged::Float { value } => Value::Real(value),
            Tagged::Text { value } => Value::Text(value),
            Tagged::Blob { base64 } => Value::Blob(BASE64.decode(base64).map_err(|_| D::Error::custom("a blob isn't base64"))?),
        }))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamRequest {
    Close {},
    Execute { stmt: Stmt },
    Batch { batch: BatchIn },
    Sequence { sql: Option<String>, sql_id: Option<i32> },
    Describe { sql: Option<String>, sql_id: Option<i32> },
    StoreSql { sql_id: i32, sql: String },
    CloseSql { sql_id: i32 },
    GetAutocommit {},
}

impl From<StreamRequest> for Request {
    fn from(r: StreamRequest) -> Self {
        match r {
            StreamRequest::Close {} => Request::Close,
            StreamRequest::Execute { stmt } => Request::Execute(stmt),
            StreamRequest::Batch { batch } => Request::Batch(batch),
            StreamRequest::Sequence { sql, sql_id } => Request::Sequence { sql, sql_id },
            StreamRequest::Describe { sql, sql_id } => Request::Describe { sql, sql_id },
            StreamRequest::StoreSql { sql_id, sql } => Request::StoreSql { sql_id, sql },
            StreamRequest::CloseSql { sql_id } => Request::CloseSql { sql_id },
            StreamRequest::GetAutocommit {} => Request::GetAutocommit,
        }
    }
}

pub fn pipeline(body: &[u8]) -> Result<(Option<String>, Vec<Request>), String> {
    #[derive(Deserialize)]
    struct Body {
        baton: Option<String>,
        requests: Vec<StreamRequest>,
    }
    let b: Body = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    Ok((b.baton, b.requests.into_iter().map(Request::from).collect()))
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

/// A client's message on a WebSocket.
pub fn message(body: &[u8]) -> Result<super::ws::Message, String> {
    use super::ws::{Job, Message};
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Client {
        Hello { jwt: Option<String> },
        Request { request_id: i32, request: Socket },
    }
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Socket {
        OpenStream { stream_id: i32 },
        CloseStream { stream_id: i32 },
        Execute { stream_id: i32, stmt: Stmt },
        Batch { stream_id: i32, batch: BatchIn },
        OpenCursor { stream_id: i32, cursor_id: i32, batch: BatchIn },
        CloseCursor { cursor_id: i32 },
        FetchCursor { cursor_id: i32, max_count: u32 },
        Sequence { stream_id: i32, sql: Option<String>, sql_id: Option<i32> },
        Describe { stream_id: i32, sql: Option<String>, sql_id: Option<i32> },
        StoreSql { sql_id: i32, sql: String },
        CloseSql { sql_id: i32 },
        GetAutocommit { stream_id: i32 },
    }
    let (request_id, r) = match serde_json::from_slice(body).map_err(|e| e.to_string())? {
        Client::Hello { jwt } => return Ok(Message::Hello { token: jwt }),
        Client::Request { request_id, request } => (request_id, request),
    };
    let job = match r {
        Socket::OpenStream { stream_id } => Job::OpenStream { stream_id },
        Socket::CloseStream { stream_id } => Job::CloseStream { stream_id },
        Socket::Execute { stream_id, stmt } => Job::Stream { stream_id, request: Request::Execute(stmt) },
        Socket::Batch { stream_id, batch } => Job::Stream { stream_id, request: Request::Batch(batch) },
        Socket::OpenCursor { stream_id, cursor_id, batch } => Job::OpenCursor { stream_id, cursor_id, batch },
        Socket::CloseCursor { cursor_id } => Job::CloseCursor { cursor_id },
        Socket::FetchCursor { cursor_id, max_count } => Job::FetchCursor { cursor_id, max_count },
        Socket::Sequence { stream_id, sql, sql_id } => Job::Stream { stream_id, request: Request::Sequence { sql, sql_id } },
        Socket::Describe { stream_id, sql, sql_id } => Job::Stream { stream_id, request: Request::Describe { sql, sql_id } },
        Socket::StoreSql { sql_id, sql } => Job::StoreSql { sql_id, sql },
        Socket::CloseSql { sql_id } => Job::CloseSql { sql_id },
        Socket::GetAutocommit { stream_id } => Job::Stream { stream_id, request: Request::GetAutocommit },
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

pub fn pipeline_answer(baton: Option<&str>, results: &[Result<Response, Failure>]) -> Vec<u8> {
    let mut out = vec![];
    put(&mut out, r#"{"baton":"#);
    json(&mut out, &baton);
    put(&mut out, r#","base_url":null,"results":"#);
    list(&mut out, results, |out, r| {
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
    });
    out.push(b'}');
    out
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
        Entry::Begin { step, columns: c } => {
            put(out, &format!(r#"{{"type":"step_begin","step":{step},"cols":"#));
            columns(out, c);
        }
        Entry::Row(row) => {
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
