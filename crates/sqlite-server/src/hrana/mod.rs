//! Hrana, libSQL's protocol: its requests and answers, whichever way they come (`http.rs`, `ws.rs`) and are encoded (`json.rs`,
//! `protobuf.rs`).

pub mod http;
pub mod json;
pub mod protobuf;
pub mod ws;

use crate::Config;
use crate::room::Counted;
use crate::stream::{Asked, Batch, Condition, Entry, Failure, Run, Step, Stream, both};
use serde::Deserialize;
use sqlite_worker::{Budget, Column, Description, Hold, Ran, Value, Who};
use std::collections::HashMap;
use std::sync::Arc;

/// A cursor's rows aren't gathered: its time bounds them.
const CURSOR: usize = 1 << 40;
/// The most SQL a client may store on a stream or a WebSocket.
const STORED: usize = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Json,
    Protobuf,
}

/// SQL, once for all that name it: a client can store a long text and name it in a few bytes, many times.
pub type Sql = Arc<str>;

pub fn sql<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Sql>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(Sql::from))
}

/// The SQL that a client stored, and what counts it.
#[derive(Default)]
pub struct Stored {
    all: HashMap<i32, Sql>,
    held: Option<Hold>,
}

impl Stored {
    pub fn put(&mut self, id: i32, sql: Sql, memory: &Arc<Budget>, who: &Who) -> Result<(), Failure> {
        if self.all.contains_key(&id) {
            return Err(Failure::new("SQL_EXISTS", format!("SQL is stored as {id} already")));
        }
        let size = sql.len() + 64;
        if self.held.as_ref().map_or(0, Hold::size) + size > STORED {
            return Err(Failure::new("SQL_STORE_FULL", format!("more than {} MB of SQL is stored: close some of it", STORED >> 20)));
        }
        let more = memory.take(who, size).map_err(crate::Refused::from)?;
        match &mut self.held {
            Some(held) => held.join(more),
            none => *none = Some(more),
        }
        self.all.insert(id, sql);
        Ok(())
    }

    fn remove(&mut self, id: i32) {
        if let (Some(sql), Some(held)) = (self.all.remove(&id), &mut self.held) {
            drop(held.split(sql.len() + 64));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// A statement as a client sends it.
#[derive(Default, Deserialize)]
pub struct Stmt {
    #[serde(default, deserialize_with = "sql")]
    pub sql: Option<Sql>,
    pub sql_id: Option<i32>,
    #[serde(default)]
    pub args: Vec<json::In>,
    #[serde(default)]
    pub named_args: Vec<Counted<NamedArg>>,
    pub want_rows: Option<bool>,
}

#[derive(Deserialize)]
pub struct NamedArg {
    pub name: String,
    pub value: json::In,
}

#[derive(Default, Deserialize)]
pub struct BatchIn {
    pub steps: Vec<Counted<StepIn>>,
}

#[derive(Deserialize)]
pub struct StepIn {
    pub condition: Option<Condition>,
    pub stmt: Stmt,
}

/// A request that a stream serves.
pub enum Request {
    Execute(Stmt),
    Batch(BatchIn),
    Sequence { sql: Option<Sql>, sql_id: Option<i32> },
    Describe { sql: Option<Sql>, sql_id: Option<i32> },
    StoreSql { sql_id: i32, sql: Sql },
    CloseSql { sql_id: i32 },
    GetAutocommit,
    Close,
}

#[derive(Debug)]
pub enum Response {
    Execute(StmtResult),
    Batch(Vec<Option<Result<StmtResult, Failure>>>),
    Sequence,
    Describe(Description),
    StoreSql,
    CloseSql,
    GetAutocommit(bool),
    Close,
}

#[derive(Debug, Default)]
pub struct StmtResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub ran: Ran,
    pub ms: f64,
    /// What counts it.
    pub held: Option<Hold>,
}

impl Response {
    /// What counts it.
    fn held(&mut self) -> Option<Hold> {
        match self {
            Response::Execute(r) => r.held.take(),
            Response::Batch(steps) => steps.iter_mut().filter_map(|s| s.as_mut()?.as_mut().ok()?.held.take()).fold(None, |all, one| both(all, Some(one))),
            _ => None,
        }
    }
}

/// The node has no room for what a request is to be told, so that isn't known: not an error that says to try again.
fn untold() -> Failure {
    Failure::new("ANSWER_LOST", "the node had no room for this answer: what was asked for may have been done")
}

fn text(sql: Option<Sql>, sql_id: Option<i32>, stored: &Stored) -> Result<Sql, Failure> {
    match (sql, sql_id) {
        (Some(sql), None) => Ok(sql),
        (None, Some(id)) => stored.all.get(&id).cloned().ok_or_else(|| Failure::new("SQL_NOT_FOUND", format!("no SQL is stored as {id}"))),
        _ => Err(Failure::new("INVALID", "a statement needs either sql or sql_id")),
    }
}

impl Stmt {
    fn resolve(self, stored: &Stored) -> Result<Asked, Failure> {
        Ok(Asked {
            sql: text(self.sql, self.sql_id, stored)?,
            args: self.args.into_iter().map(|v| v.0).collect(),
            named: self.named_args.into_iter().map(|Counted(a)| (a.name, a.value.0)).collect(),
            want_rows: self.want_rows.unwrap_or(true),
        })
    }
}

impl BatchIn {
    fn resolve(self, stored: &Stored) -> Result<Batch, Failure> {
        let steps = self.steps.into_iter().map(|Counted(s)| Ok(Step { condition: s.condition, asked: s.stmt.resolve(stored)? })).collect::<Result<_, Failure>>()?;
        Ok(Batch { steps })
    }
}

/// Serve one request of a stream.
async fn serve(stream: &mut Stream, request: Request, cfg: &Config) -> Result<Response, Failure> {
    let served = answer(stream, request, cfg).await;
    served.map_err(|e| stream.failed(e))
}

async fn answer(stream: &mut Stream, request: Request, cfg: &Config) -> Result<Response, Failure> {
    Ok(match request {
        Request::Execute(stmt) => {
            let statement = stmt.resolve(&stream.stored)?.statement();
            let start = std::time::Instant::now();
            let a = stream.execute(statement, cfg).await?;
            Response::Execute(StmtResult { columns: a.columns, rows: a.rows, ran: a.ran, ms: start.elapsed().as_secs_f64() * 1000.0, held: a.hold })
        }
        Request::Batch(batch) => {
            let run = Run::new(batch.resolve(&stream.stored)?);
            Response::Batch(gather(run, stream, cfg).await)
        }
        Request::Sequence { sql, sql_id } => {
            let sql = text(sql, sql_id, &stream.stored)?.to_string();
            stream.sequence(sql, cfg).await?;
            Response::Sequence
        }
        Request::Describe { sql, sql_id } => {
            let sql = text(sql, sql_id, &stream.stored)?.to_string();
            Response::Describe(stream.describe(sql, cfg).await?)
        }
        Request::StoreSql { sql_id, sql } => {
            stream.store(sql_id, sql)?;
            Response::StoreSql
        }
        Request::CloseSql { sql_id } => {
            stream.stored.remove(sql_id);
            Response::CloseSql
        }
        Request::GetAutocommit => Response::GetAutocommit(stream.autocommit()),
        Request::Close => Response::Close,
    })
}

/// A batch's results as a whole. If it can't go on, that is the error of the step it came to: what the steps before it did is told
/// all the same, for some of it may be committed.
async fn gather(mut run: Run, stream: &mut Stream, cfg: &Config) -> Vec<Option<Result<StmtResult, Failure>>> {
    let mut results: Vec<Option<Result<StmtResult, Failure>>> = (0..run.steps()).map(|_| None).collect();
    let (mut at, mut start) = (0, std::time::Instant::now());
    while let Some(entry) = run.next(stream, cfg).await {
        match entry {
            Entry::Begin { step, columns, held } => {
                (at, start) = (step as usize, std::time::Instant::now());
                results[at] = Some(Ok(StmtResult { columns, held, ..Default::default() }));
            }
            Entry::Row(row, held) => {
                if let Some(Ok(r)) = &mut results[at] {
                    r.held = both(r.held.take(), Some(held));
                    r.rows.push(row);
                }
            }
            Entry::End(ran) => {
                if let Some(Ok(r)) = &mut results[at] {
                    (r.ran, r.ms) = (ran, start.elapsed().as_secs_f64() * 1000.0);
                }
            }
            Entry::StepError { step, error } => results[step as usize] = Some(Err(error)),
            Entry::Error(e) => {
                if let Some(at) = run.failed() {
                    results[at] = Some(Err(e));
                }
                // (Something of it may still run on the stream's connection, or have a transaction open that nothing ends.)
                stream.expire();
            }
        }
    }
    results
}
