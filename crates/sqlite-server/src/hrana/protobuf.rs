//! Hrana in Protocol Buffers: the messages of the specification's appendix, read and written by hand, as they're few.

use super::ws::{Answer, Job, Message, Reply};
use super::{BatchIn, NamedArg, Request, Response, StepIn, Stmt, StmtResult, json::In};
use crate::room;
use crate::stream::{Condition, Entry, Failure};
use sqlite_worker::{Column, Value};

/// How deep conditions may be nested.
const DEPTH: usize = 100;

type R<T> = Result<T, String>;

enum Field<'a> {
    Varint(u64),
    Double(u64),
    Bytes(&'a [u8]),
}

impl<'a> Field<'a> {
    fn int(&self) -> R<i32> {
        match self {
            Field::Varint(v) => Ok(*v as i32),
            _ => Err("a number was expected".into()),
        }
    }

    fn bytes(&self) -> R<&'a [u8]> {
        match self {
            Field::Bytes(b) => Ok(b),
            _ => Err("bytes were expected".into()),
        }
    }

    fn text(&self) -> R<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| "a string isn't UTF-8".into())
    }
}

fn varint(b: &mut &[u8]) -> R<u64> {
    let mut v = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = b.split_first().ok_or("the message ends too early")?;
        *b = rest;
        v |= ((first & 0x7f) as u64) << shift;
        if first & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err("a number is too long".into())
}

fn take<'a>(b: &mut &'a [u8], n: u64) -> R<&'a [u8]> {
    let n = usize::try_from(n).ok().filter(|n| *n <= b.len()).ok_or("the message ends too early")?;
    let (taken, rest) = b.split_at(n);
    *b = rest;
    Ok(taken)
}

/// Every field of a message, in order. Fixed 32-bit fields aren't used, and unknown fields are the caller's to ignore.
fn fields<'a>(mut b: &'a [u8], mut each: impl FnMut(u64, Field<'a>) -> R<()>) -> R<()> {
    while !b.is_empty() {
        let key = varint(&mut b)?;
        let field = match key & 7 {
            0 => Field::Varint(varint(&mut b)?),
            1 => Field::Double(u64::from_le_bytes(take(&mut b, 8)?.try_into().unwrap())),
            2 => {
                let n = varint(&mut b)?;
                Field::Bytes(take(&mut b, n)?)
            }
            5 => {
                take(&mut b, 4)?;
                continue;
            }
            _ => return Err("an unknown kind of field".into()),
        };
        each(key >> 3, field)?;
    }
    Ok(())
}

fn read_value(b: &[u8]) -> R<In> {
    room::take::<Value>()?;
    let mut v = Value::Null;
    fields(b, |n, f| {
        v = match (n, f) {
            (1, _) => Value::Null,
            (2, Field::Varint(z)) => Value::Integer((z >> 1) as i64 ^ -((z & 1) as i64)),
            (3, Field::Double(bits)) => Value::Real(f64::from_bits(bits)),
            (4, f) => Value::Text(f.text()?),
            (5, f) => Value::Blob(f.bytes()?.to_vec()),
            _ => return Ok(()),
        };
        Ok(())
    })?;
    Ok(In(v))
}

fn read_stmt(b: &[u8]) -> R<Stmt> {
    let mut s = Stmt::default();
    fields(b, |n, f| {
        match n {
            1 => s.sql = Some(f.text()?.into()),
            2 => s.sql_id = Some(f.int()?),
            3 => s.args.push(read_value(f.bytes()?)?),
            4 => {
                room::take::<NamedArg>()?;
                let mut a = NamedArg { name: String::new(), value: In(Value::Null) };
                fields(f.bytes()?, |n, f| {
                    match n {
                        1 => a.name = f.text()?,
                        2 => a.value = read_value(f.bytes()?)?,
                        _ => {}
                    }
                    Ok(())
                })?;
                s.named_args.push(room::Counted(a));
            }
            5 => s.want_rows = Some(f.int()? != 0),
            _ => {}
        }
        Ok(())
    })?;
    Ok(s)
}

fn read_condition(b: &[u8], depth: usize) -> R<Condition> {
    if depth > DEPTH {
        return Err("conditions are nested too deep".into());
    }
    room::take::<Condition>()?;
    let list = |b: &[u8]| {
        let mut conds = vec![];
        fields(b, |n, f| {
            if n == 1 {
                conds.push(read_condition(f.bytes()?, depth + 1)?);
            }
            Ok(())
        })?;
        Ok::<_, String>(conds)
    };
    let mut c = None;
    fields(b, |n, f| {
        c = Some(match n {
            1 => Condition::Ok { step: f.int()? as u32 },
            2 => Condition::Error { step: f.int()? as u32 },
            3 => Condition::Not { cond: Box::new(read_condition(f.bytes()?, depth + 1)?) },
            4 => Condition::And { conds: list(f.bytes()?)? },
            5 => Condition::Or { conds: list(f.bytes()?)? },
            6 => Condition::IsAutocommit {},
            _ => return Ok(()),
        });
        Ok(())
    })?;
    c.ok_or_else(|| "a condition says nothing".into())
}

fn read_batch(b: &[u8]) -> R<BatchIn> {
    let mut batch = BatchIn::default();
    fields(b, |n, f| {
        if n == 1 {
            room::take::<StepIn>()?;
            let mut step = StepIn { condition: None, stmt: Stmt::default() };
            fields(f.bytes()?, |n, f| {
                match n {
                    1 => step.condition = Some(read_condition(f.bytes()?, 0)?),
                    2 => step.stmt = read_stmt(f.bytes()?)?,
                    _ => {}
                }
                Ok(())
            })?;
            batch.steps.push(room::Counted(step));
        }
        Ok(())
    })?;
    Ok(batch)
}

/// The fields that requests are made of. Their numbers differ: a WebSocket's come after the stream's id.
#[derive(Default)]
struct Parts {
    ids: [i32; 2],
    stmt: Stmt,
    batch: BatchIn,
    sql: Option<super::Sql>,
    sql_id: Option<i32>,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Id(usize),
    Stmt,
    Batch,
    Sql,
    SqlId,
}

fn parts(b: &[u8], which: &[Part]) -> R<Parts> {
    let mut p = Parts::default();
    fields(b, |n, f| {
        match (n as usize).checked_sub(1).and_then(|i| which.get(i)) {
            Some(Part::Id(i)) => p.ids[*i] = f.int()?,
            Some(Part::Stmt) => p.stmt = read_stmt(f.bytes()?)?,
            Some(Part::Batch) => p.batch = read_batch(f.bytes()?)?,
            Some(Part::Sql) => p.sql = Some(f.text()?.into()),
            Some(Part::SqlId) => p.sql_id = Some(f.int()?),
            None => {}
        }
        Ok(())
    })?;
    Ok(p)
}

/// `StreamRequest`.
fn read_request(b: &[u8]) -> R<Request> {
    room::take::<Request>()?;
    let mut r = None;
    fields(b, |n, f| {
        let b = f.bytes()?;
        r = Some(match n {
            1 => Request::Close,
            2 => Request::Execute(parts(b, &[Part::Stmt])?.stmt),
            3 => Request::Batch(parts(b, &[Part::Batch])?.batch),
            4 | 5 => {
                let Parts { sql, sql_id, .. } = parts(b, &[Part::Sql, Part::SqlId])?;
                if n == 4 { Request::Sequence { sql, sql_id } } else { Request::Describe { sql, sql_id } }
            }
            6 => {
                let p = parts(b, &[Part::SqlId, Part::Sql])?;
                Request::StoreSql { sql_id: p.sql_id.unwrap_or(0), sql: p.sql.unwrap_or_else(|| "".into()) }
            }
            7 => Request::CloseSql { sql_id: parts(b, &[Part::SqlId])?.sql_id.unwrap_or(0) },
            8 => Request::GetAutocommit,
            _ => return Err("an unknown request".into()),
        });
        Ok(())
    })?;
    r.ok_or_else(|| "an empty request".into())
}

pub fn pipeline(b: &[u8]) -> R<(Option<String>, Vec<Request>)> {
    let (mut baton, mut requests) = (None, vec![]);
    fields(b, |n, f| {
        match n {
            1 => baton = Some(f.text()?),
            2 => requests.push(read_request(f.bytes()?)?),
            _ => {}
        }
        Ok(())
    })?;
    Ok((baton, requests))
}

pub fn cursor(b: &[u8]) -> R<(Option<String>, BatchIn)> {
    let (mut baton, mut batch) = (None, BatchIn::default());
    fields(b, |n, f| {
        match n {
            1 => baton = Some(f.text()?),
            2 => batch = read_batch(f.bytes()?)?,
            _ => {}
        }
        Ok(())
    })?;
    Ok((baton, batch))
}

/// Which request a `ClientMsg` is, whatever it asks for.
pub fn request_id(b: &[u8]) -> Option<i32> {
    let mut id = None;
    let read = fields(b, |n, f| {
        if n != 2 {
            return Ok(());
        }
        id = Some(0);
        fields(f.bytes()?, |n, f| {
            if n == 1 {
                id = Some(f.int()?);
            }
            Ok(())
        })
    });
    read.ok().and(id)
}

/// `ClientMsg`.
pub fn message(b: &[u8]) -> R<Message> {
    let mut m = None;
    fields(b, |n, f| {
        match n {
            1 => {
                let mut token = None;
                fields(f.bytes()?, |n, f| {
                    if n == 1 {
                        token = Some(f.text()?);
                    }
                    Ok(())
                })?;
                m = Some(Message::Hello { token });
            }
            2 => {
                let (mut request_id, mut job) = (0, None);
                fields(f.bytes()?, |n, f| {
                    if n == 1 {
                        request_id = f.int()?;
                    } else {
                        job = Some(read_job(n, f.bytes()?)?);
                    }
                    Ok(())
                })?;
                m = Some(Message::Request { request_id, job: job.ok_or("an empty request")? });
            }
            _ => {}
        }
        Ok(())
    })?;
    m.ok_or_else(|| "an empty message".into())
}

fn read_job(n: u64, b: &[u8]) -> R<Job> {
    use Part::*;
    let which: &[Part] = match n {
        2 | 3 | 13 => &[Id(0)],
        4 => &[Id(0), Stmt],
        5 => &[Id(0), Batch],
        6 => &[Id(0), Id(1), Batch],
        7 | 8 => &[Id(0), Id(1)],
        9 | 10 => &[Id(0), Sql, SqlId],
        11 => &[SqlId, Sql],
        12 => &[SqlId],
        _ => return Err("an unknown request".into()),
    };
    let Parts { ids: [stream_id, second], stmt, batch, sql, sql_id } = parts(b, which)?;
    let stream = |request| Job::Stream { stream_id, request };
    Ok(match n {
        2 => Job::OpenStream { stream_id },
        3 => Job::CloseStream { stream_id },
        4 => stream(Request::Execute(stmt)),
        5 => stream(Request::Batch(batch)),
        6 => Job::OpenCursor { stream_id, cursor_id: second, batch },
        7 => Job::CloseCursor { cursor_id: stream_id },
        8 => Job::FetchCursor { cursor_id: stream_id, max_count: second as u32 },
        9 => stream(Request::Sequence { sql, sql_id }),
        10 => stream(Request::Describe { sql, sql_id }),
        11 => Job::StoreSql { sql_id: sql_id.unwrap_or(0), sql: sql.unwrap_or_else(|| "".into()) },
        12 => Job::CloseSql { sql_id: sql_id.unwrap_or(0) },
        _ => stream(Request::GetAutocommit),
    })
}

/// A message being written.
#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    fn number(&mut self, field: u64, v: u64) {
        self.varint(field << 3);
        self.varint(v);
    }

    fn signed(&mut self, field: u64, v: i64) {
        self.number(field, ((v << 1) ^ (v >> 63)) as u64);
    }

    fn bytes(&mut self, field: u64, b: &[u8]) {
        self.varint(field << 3 | 2);
        self.varint(b.len() as u64);
        self.0.extend_from_slice(b);
    }

    fn message(&mut self, field: u64, write: impl FnOnce(&mut W)) {
        let mut inner = W::default();
        write(&mut inner);
        self.bytes(field, &inner.0);
    }
}

fn write_value(w: &mut W, v: &Value) {
    match v {
        Value::Null => w.bytes(1, &[]),
        Value::Integer(n) => w.signed(2, *n),
        Value::Real(n) => {
            w.varint(3 << 3 | 1);
            w.0.extend_from_slice(&n.to_bits().to_le_bytes());
        }
        Value::Text(s) => w.bytes(4, s.as_bytes()),
        Value::Blob(b) => w.bytes(5, b),
    }
}

fn write_row(w: &mut W, row: &[Value]) {
    for v in row {
        w.message(1, |w| write_value(w, v));
    }
}

fn write_columns(w: &mut W, field: u64, columns: &[Column]) {
    for c in columns {
        w.message(field, |w| {
            w.bytes(1, c.name.as_bytes());
            if let Some(t) = &c.decltype {
                w.bytes(2, t.as_bytes());
            }
        });
    }
}

fn write_error(w: &mut W, e: &Failure) {
    w.bytes(1, e.message.as_bytes());
    w.bytes(2, e.code.as_bytes());
}

/// (The protobuf schema has no place for the rows read and written.)
fn write_result(w: &mut W, r: &StmtResult) {
    write_columns(w, 1, &r.columns);
    for row in &r.rows {
        w.message(2, |w| write_row(w, row));
    }
    w.number(3, r.ran.changes);
    w.signed(4, r.ran.last_insert_rowid);
}

fn write_batch(w: &mut W, steps: &[Option<Result<StmtResult, Failure>>]) {
    for (i, s) in steps.iter().enumerate() {
        match s {
            Some(Ok(r)) => w.message(1, |w| {
                w.number(1, i as u64);
                w.message(2, |w| write_result(w, r));
            }),
            Some(Err(e)) => w.message(2, |w| {
                w.number(1, i as u64);
                w.message(2, |w| write_error(w, e));
            }),
            None => {}
        }
    }
}

/// What's inside a response's message; where it goes is the caller's to know.
fn write_response(w: &mut W, r: &Response) {
    match r {
        Response::Execute(r) => w.message(1, |w| write_result(w, r)),
        Response::Batch(steps) => w.message(1, |w| write_batch(w, steps)),
        Response::Describe(d) => w.message(1, |w| {
            for p in &d.params {
                w.message(1, |w| {
                    if let Some(name) = p {
                        w.bytes(1, name.as_bytes());
                    }
                });
            }
            write_columns(w, 2, &d.columns);
            w.number(3, d.is_explain as u64);
            w.number(4, d.is_readonly as u64);
        }),
        Response::GetAutocommit(is) => w.number(1, *is as u64),
        Response::Sequence | Response::StoreSql | Response::CloseSql | Response::Close => {}
    }
}

/// One result of the answer to a pipeline. (Its fields come in any order.)
pub fn put_result(out: &mut Vec<u8>, r: &Result<Response, Failure>) {
    let mut w = W(std::mem::take(out));
    w.message(3, |w| match r {
        Ok(r) => w.message(1, |w| {
            let field = match r {
                Response::Close => 1,
                Response::Execute(_) => 2,
                Response::Batch(_) => 3,
                Response::Sequence => 4,
                Response::Describe(_) => 5,
                Response::StoreSql => 6,
                Response::CloseSql => 7,
                Response::GetAutocommit(_) => 8,
            };
            w.message(field, |w| write_response(w, r));
        }),
        Err(e) => w.message(2, |w| write_error(w, e)),
    });
    *out = w.0;
}

pub fn end_results(out: &mut Vec<u8>, baton: Option<&str>) {
    let mut w = W(std::mem::take(out));
    if let Some(b) = baton {
        w.bytes(1, b.as_bytes());
    }
    *out = w.0;
}

pub fn error(e: &Failure) -> Vec<u8> {
    let mut w = W::default();
    write_error(&mut w, e);
    w.0
}

/// With its length before it, as every message of a cursor's body.
fn delimited(message: W) -> Vec<u8> {
    let mut w = W::default();
    w.varint(message.0.len() as u64);
    w.0.extend(message.0);
    w.0
}

pub fn cursor_head(baton: Option<&str>) -> Vec<u8> {
    let mut w = W::default();
    if let Some(b) = baton {
        w.bytes(1, b.as_bytes());
    }
    delimited(w)
}

fn write_entry(w: &mut W, e: &Entry) {
    match e {
        Entry::Begin { step, columns, .. } => w.message(1, |w| {
            w.number(1, *step as u64);
            write_columns(w, 2, columns);
        }),
        Entry::End(ran) => w.message(2, |w| {
            w.number(1, ran.changes);
            w.signed(2, ran.last_insert_rowid);
        }),
        Entry::StepError { step, error } => w.message(3, |w| {
            w.number(1, *step as u64);
            w.message(2, |w| write_error(w, error));
        }),
        Entry::Row(row, _) => w.message(4, |w| write_row(w, row)),
        Entry::Error(e) => w.message(5, |w| write_error(w, e)),
    }
}

pub fn entry(out: &mut Vec<u8>, e: &Entry) {
    let mut w = W::default();
    write_entry(&mut w, e);
    out.extend(delimited(w));
}

/// `ServerMsg`.
pub fn server(m: &Answer) -> Vec<u8> {
    let mut w = W::default();
    match m {
        Answer::Hello(Ok(())) => w.bytes(1, &[]),
        Answer::Hello(Err(e)) => w.message(2, |w| w.message(1, |w| write_error(w, e))),
        Answer::Response(id, Ok(r)) => w.message(3, |w| {
            w.number(1, *id as i64 as u64);
            match r {
                Reply::OpenStream => w.bytes(2, &[]),
                Reply::OpenCursor => w.bytes(6, &[]),
                Reply::CloseCursor => w.bytes(7, &[]),
                Reply::FetchCursor { entries, done } => w.message(8, |w| {
                    for e in entries {
                        w.message(1, |w| write_entry(w, e));
                    }
                    w.number(2, *done as u64);
                }),
                Reply::Stream(r) => {
                    let field = match r {
                        Response::Close => 3,
                        Response::Execute(_) => 4,
                        Response::Batch(_) => 5,
                        Response::Sequence => 9,
                        Response::Describe(_) => 10,
                        Response::StoreSql => 11,
                        Response::CloseSql => 12,
                        Response::GetAutocommit(_) => 13,
                    };
                    w.message(field, |w| write_response(w, r));
                }
            }
        }),
        Answer::Response(id, Err(e)) => w.message(4, |w| {
            w.number(1, *id as i64 as u64);
            w.message(2, |w| write_error(w, e));
        }),
    }
    w.0
}
