//! A stream: what Hrana calls a connection. It has one of the database's while it needs it.

use crate::hrana::{Sql, Stored};
use crate::{Caller, Config, Refused};
use sqlite_worker::{Answer, Bounds, Budget, Conn, Error, Event, Hold, Ran, SqlError, Statement, Told, Value, columns_size};
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::time::Instant;

/// Why a request of a stream failed, for its client.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub message: String,
    /// What libSQL's clients know: `SQLITE_CONSTRAINT`.
    pub code: &'static str,
    /// Exactly: `SQLITE_CONSTRAINT_UNIQUE`.
    pub extended: Option<&'static str>,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure { message: message.into(), code, extended: None }
    }
}

impl From<SqlError> for Failure {
    fn from(e: SqlError) -> Self {
        Failure { message: e.message, code: sqlite_worker::primary_code_name(e.code), extended: Some(sqlite_worker::code_name(e.code)) }
    }
}

impl From<Refused> for Failure {
    fn from(e: Refused) -> Self {
        Failure::new(e.code, e.message)
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        match e {
            Error::Sql(e) => e.into(),
            e => Refused::from(e).into(),
        }
    }
}

pub struct Stream {
    pub caller: Caller,
    /// SQL texts that a client stored for the stream (Hrana over HTTP).
    pub stored: Stored,
    conn: Option<Conn>,
    /// What a connection that was lost had said, until it's stored.
    told: Option<Told>,
    /// Since when it holds the write lock.
    writing: Option<Instant>,
    /// It lost its connection, and maybe a transaction: nothing runs on it any more, for it would run outside of that transaction.
    dead: Option<Failure>,
    /// How much the answers of the request being served may still take, and until when it may run.
    room: usize,
    until: Instant,
    pub last_used: Instant,
    memory: Arc<Budget>,
    /// Its place among the streams of its database.
    _place: Option<Hold>,
}

impl Stream {
    pub fn new(caller: Caller, memory: Arc<Budget>, place: Option<Hold>) -> Self {
        let now = Instant::now();
        Stream { caller, stored: Stored::default(), conn: None, told: None, writing: None, dead: None, room: 0, until: now, last_used: now, memory, _place: place }
    }

    /// Before each request of a client, whose answer may take so much.
    pub fn begin(&mut self, room: usize, cfg: &Config) {
        (self.room, self.until) = (room, Instant::now() + cfg.request_time);
    }

    /// The next request of the same answer.
    pub fn begin_next(&mut self, room: usize) {
        self.room = room;
    }

    /// So much of the answer was written: the rest has what's left.
    pub fn wrote(&mut self, n: usize) {
        self.room = self.room.saturating_sub(n);
    }

    /// Keep SQL for its client.
    pub fn store(&mut self, id: i32, sql: Sql) -> Result<(), Failure> {
        self.stored.put(id, sql, &self.memory, &self.caller.who())
    }

    /// Something its answer takes of the node's memory.
    pub fn hold(&self, n: usize) -> Result<Hold, Failure> {
        Ok(self.memory.take(&self.caller.who(), n).map_err(Refused::from)?)
    }

    pub fn room(&self) -> usize {
        self.room
    }

    pub fn autocommit(&self) -> bool {
        self.conn.as_ref().is_none_or(|c| c.state().autocommit)
    }

    pub fn dead(&self) -> bool {
        self.dead.is_some()
    }

    /// Whether it keeps the database awake.
    pub fn awake(&self) -> bool {
        self.conn.is_some()
    }

    /// When it's to be given up if its client says nothing until then.
    pub fn expires(&self, cfg: &Config) -> Instant {
        match self.writing {
            Some(since) => (self.last_used + cfg.writer_idle).min(since + cfg.writer_time),
            None => self.last_used + cfg.stream_idle,
        }
    }

    /// Give the connection back. A transaction that was open is rolled back, and the client is told.
    pub fn expire(&mut self) {
        if !self.autocommit() {
            self.dead = Some(Failure::new("TRANSACTION_CLOSED", "the transaction was rolled back: its client was away for too long, or it held the write lock for too long"));
        }
        if let Some(c) = self.conn.take() {
            self.told = Some(c.told());
        }
        self.writing = None;
    }

    /// A connection to run something on now, and the bounds of that.
    async fn ready(&mut self, cfg: &Config) -> Result<(&mut Conn, Bounds), Failure> {
        let now = Instant::now();
        let mut until = self.until.min(now + cfg.statement_time);
        if let Some(since) = self.writing {
            // (Also within one request: others wait for the lock.)
            if now >= since + cfg.writer_time {
                self.expire();
            }
            until = until.min(since + cfg.writer_time);
        }
        if let Some(why) = &self.dead {
            return Err(why.clone());
        }
        if now >= self.until {
            return Err(Failure::new("REQUEST_TIMEOUT", format!("the request ran for {} s: send less at once", cfg.request_time.as_secs())));
        }
        if self.conn.is_none() {
            match connect(&self.caller).await {
                Ok(c) => self.conn = Some(c),
                Err(e) => {
                    self.dead = Some(e.clone());
                    return Err(e);
                }
            }
        }
        let bounds = Bounds { read_only: self.caller.read_only, time_ms: until.saturating_duration_since(now).as_millis() as u64, answer_bytes: self.room as u64, truncate: false };
        // (What it runs may take the write lock at once.)
        self.last_used = now;
        Ok((self.conn.as_mut().expect("just set"), bounds))
    }

    /// After each statement, however it ended.
    fn after(&mut self, error: Option<&Error>) {
        if let Some(e) = error
            && !matches!(e, Error::Sql(_))
        {
            self.told = self.conn.take().map(|c| c.told());
            self.dead = Some(Failure::new("STREAM_CLOSED", e.to_string()));
        }
        let writing = self.conn.as_ref().is_some_and(|c| c.state().writing);
        self.writing = if writing { self.writing.or(Some(self.last_used)) } else { None };
        self.last_used = Instant::now();
    }

    pub async fn execute(&mut self, statement: Statement, cfg: &Config) -> Result<Answer, Failure> {
        let (conn, bounds) = self.ready(cfg).await?;
        let r = conn.execute(statement, bounds).await;
        self.after(r.as_ref().err());
        Ok(r?)
    }

    pub async fn sequence(&mut self, sql: String, cfg: &Config) -> Result<(), Failure> {
        let (conn, bounds) = self.ready(cfg).await?;
        let r = conn.sequence(sql, bounds).await;
        self.after(r.as_ref().err());
        r?;
        Ok(())
    }

    pub async fn describe(&mut self, sql: String, cfg: &Config) -> Result<sqlite_worker::Description, Failure> {
        let (conn, _) = self.ready(cfg).await?;
        let r = conn.describe(sql).await;
        self.after(r.as_ref().err());
        Ok(r?)
    }

    /// Returns once all it told is stored. Before every answer to a client.
    pub async fn settle(&mut self) -> Result<(), Failure> {
        let Some(told) = self.told.take().or_else(|| self.conn.as_ref().map(Conn::told)) else { return Ok(()) };
        if let Err(e) = told.settle().await {
            // Whether its last commits are stored is unknown: nothing goes on from them.
            self.conn = None;
            let e = Failure::from(e);
            self.dead = Some(e.clone());
            return Err(e);
        }
        Ok(())
    }
}

/// A connection of the caller's database, which is woken if it sleeps.
pub async fn connect(caller: &Caller) -> Result<Conn, Failure> {
    match caller.database.open().await?.connect().await {
        // It was closed under everybody in between: restored, or gone to another node.
        Err(Error::Closed) => Ok(caller.database.open().await?.connect().await?),
        other => Ok(other?),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub condition: Option<Condition>,
    pub asked: Asked,
}

/// A statement before it runs.
#[derive(Clone, Debug)]
pub struct Asked {
    pub sql: Sql,
    pub args: Vec<Value>,
    pub named: Vec<(String, Value)>,
    pub want_rows: bool,
}

impl Asked {
    /// (Only the one that runs has a copy of its SQL.)
    pub fn statement(self) -> Statement {
        Statement { sql: self.sql.to_string(), args: self.args, named: self.named, want_rows: self.want_rows }
    }
}

#[derive(Clone, Debug)]
pub enum Condition {
    Ok { step: u32 },
    Error { step: u32 },
    Not { cond: Box<Condition> },
    And { conds: Vec<Condition> },
    Or { conds: Vec<Condition> },
    IsAutocommit {},
}

/// What a batch says, in order.
#[derive(Clone, Debug)]
pub enum Entry {
    Begin { step: u32, columns: Vec<sqlite_worker::Column> },
    Row(Vec<sqlite_worker::Value>),
    End(Ran),
    StepError { step: u32, error: Failure },
    /// The batch can't go on.
    Error(Failure),
}

/// What the result of a step takes besides its rows.
const STEP: usize = 256;

/// A batch that runs as its entries are read.
pub struct Run {
    steps: VecDeque<Step>,
    /// What `ready` takes.
    held: Option<Hold>,
    /// How each step so far ended; `None`: it was skipped.
    ended: Vec<Option<bool>>,
    /// The step that runs, and whether its `Begin` was said.
    running: Option<(u32, bool)>,
    ready: VecDeque<Entry>,
    failed: bool,
}

impl Run {
    pub fn new(batch: Batch) -> Self {
        Run { steps: batch.steps.into(), held: None, ended: vec![], running: None, ready: VecDeque::new(), failed: false }
    }

    /// Its steps, before it runs.
    pub fn steps(&self) -> usize {
        self.steps.len()
    }

    /// The next entry; none when the batch is over.
    pub async fn next(&mut self, stream: &mut Stream, cfg: &Config) -> Option<Entry> {
        loop {
            if let Some(e) = self.ready.pop_front() {
                return Some(e);
            }
            if self.failed {
                return None;
            }
            if let Some((step, begun)) = self.running {
                self.go_on(stream, step, begun).await;
                continue;
            }
            let step = self.steps.pop_front()?;
            if step.condition.is_some_and(|c| !self.holds(&c, stream)) {
                self.ended.push(None);
                continue;
            }
            let at = self.ended.len() as u32;
            let started = match stream.ready(cfg).await {
                Ok((c, bounds)) => c.start(step.asked.statement(), bounds).await.map_err(|e| {
                    stream.after(Some(&e));
                    Failure::from(e)
                }),
                Err(e) => Err(e),
            };
            match started {
                Ok(()) => self.running = Some((at, false)),
                Err(e) => self.fail(e),
            }
        }
    }

    /// Its client wants no more. A statement that has more to say is read to its end, so that the stream can go on; one that has
    /// too much ends with the time it may take.
    pub async fn close(mut self, stream: &mut Stream) {
        self.steps.clear();
        while let Some((step, begun)) = self.running {
            self.ready.clear();
            self.go_on(stream, step, begun).await;
        }
    }

    async fn go_on(&mut self, stream: &mut Stream, step: u32, begun: bool) {
        let Some(conn) = &mut stream.conn else { return self.fail(Failure::new("connection_lost", "the connection was lost")) };
        let event = conn.next().await;
        let begin = |ready: &mut VecDeque<Entry>, columns| {
            if !begun {
                ready.push_back(Entry::Begin { step, columns });
            }
        };
        match event {
            Ok(Event::Columns(columns, _)) => {
                stream.wrote(columns_size(&columns));
                begin(&mut self.ready, columns);
            }
            Ok(Event::Rows(rows, held)) => {
                stream.wrote(held.size());
                self.held = Some(held);
                self.ready.extend(rows.into_iter().map(Entry::Row));
            }
            Ok(Event::End(Ok(ran))) => {
                begin(&mut self.ready, vec![]);
                stream.after(None);
                stream.wrote(STEP);
                self.ready.push_back(Entry::End(ran));
                self.ended.push(Some(true));
                self.running = None;
                return;
            }
            Ok(Event::End(Err(e))) => {
                stream.after(None);
                stream.wrote(STEP + e.message.len());
                self.ready.push_back(Entry::StepError { step, error: e.into() });
                self.ended.push(Some(false));
                self.running = None;
                return;
            }
            Err(e) => {
                stream.after(Some(&e));
                return self.fail(e.into());
            }
        }
        self.running = Some((step, true));
    }

    fn fail(&mut self, e: Failure) {
        self.failed = true;
        self.running = None;
        self.ready.push_back(Entry::Error(e));
    }

    fn holds(&self, c: &Condition, stream: &Stream) -> bool {
        let ended = |step: &u32| self.ended.get(*step as usize).copied().flatten();
        match c {
            Condition::Ok { step } => ended(step) == Some(true),
            Condition::Error { step } => ended(step) == Some(false),
            Condition::Not { cond } => !self.holds(cond, stream),
            Condition::And { conds } => conds.iter().all(|c| self.holds(c, stream)),
            Condition::Or { conds } => conds.iter().any(|c| self.holds(c, stream)),
            Condition::IsAutocommit {} => stream.autocommit(),
        }
    }
}
