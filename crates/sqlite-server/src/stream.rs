//! A stream: what Hrana calls a connection. It has one of the database's while it needs it.

use crate::{Caller, Config, Refused, Usage};
use sqlite_worker::{Answer, Bounds, Conn, Error, Event, Ran, SqlError, Statement};
use std::collections::{HashMap, VecDeque};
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
    pub stored: HashMap<i32, String>,
    conn: Option<Conn>,
    /// Since when it holds the write lock.
    writing: Option<Instant>,
    /// It lost its connection, and maybe a transaction: nothing runs on it any more, for it would run outside of that transaction.
    dead: Option<Failure>,
    /// How much the answers of the request being served may still take.
    room: usize,
    pub last_used: Instant,
}

impl Stream {
    pub fn new(caller: Caller) -> Self {
        Stream { caller, stored: HashMap::new(), conn: None, writing: None, dead: None, room: 0, last_used: Instant::now() }
    }

    /// Before each request of a client.
    pub fn begin(&mut self, cfg: &Config) {
        self.room = cfg.answer_bytes;
    }

    /// The same for a cursor, whose rows aren't gathered: time bounds it.
    pub fn begin_cursor(&mut self) {
        self.room = 1 << 40;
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
        (self.conn, self.writing) = (None, None);
    }

    fn bounds(&self, cfg: &Config) -> Bounds {
        let left = self.writing.map_or(cfg.statement_time, |since| cfg.statement_time.min((since + cfg.writer_time).saturating_duration_since(Instant::now())));
        Bounds { read_only: self.caller.read_only, time_ms: left.as_millis() as u64, answer_bytes: self.room as u64, truncate: false }
    }

    async fn conn(&mut self) -> Result<&mut Conn, Failure> {
        if let Some(why) = &self.dead {
            return Err(why.clone());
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
        Ok(self.conn.as_mut().expect("just set"))
    }

    /// After each statement, however it ended.
    fn after(&mut self, ran: Option<&Ran>, error: Option<&Error>) {
        if let Some(ran) = ran {
            self.caller.database.used(Usage::from(ran));
        }
        if let Some(e) = error
            && !matches!(e, Error::Sql(_))
        {
            self.conn = None;
            self.dead = Some(Failure::new("STREAM_CLOSED", e.to_string()));
        }
        let writing = self.conn.as_ref().is_some_and(|c| c.state().writing);
        self.writing = if writing { self.writing.or(Some(Instant::now())) } else { None };
        self.last_used = Instant::now();
    }

    pub async fn execute(&mut self, statement: Statement, cfg: &Config) -> Result<Answer, Failure> {
        let bounds = self.bounds(cfg);
        let r = self.conn().await?.execute(statement, bounds).await;
        self.after(r.as_ref().ok().map(|a| &a.ran), r.as_ref().err());
        let answer = r?;
        self.room -= self.room.min(answer.rows.iter().flatten().map(|v| v.size()).sum());
        Ok(answer)
    }

    pub async fn sequence(&mut self, sql: String, cfg: &Config) -> Result<(), Failure> {
        let bounds = self.bounds(cfg);
        let r = self.conn().await?.sequence(sql, bounds).await;
        self.after(r.as_ref().ok(), r.as_ref().err());
        r?;
        Ok(())
    }

    pub async fn describe(&mut self, sql: String) -> Result<sqlite_worker::Description, Failure> {
        let r = self.conn().await?.describe(sql).await;
        self.after(None, r.as_ref().err());
        Ok(r?)
    }

    /// Returns once all it told is stored. Before every answer to a client.
    pub async fn settle(&mut self) -> Result<(), Failure> {
        let Some(c) = &self.conn else { return Ok(()) };
        if let Err(e) = c.settle().await {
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
        // It went to sleep in between.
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
    pub statement: Statement,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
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

/// A batch that runs as its entries are read.
pub struct Run {
    steps: VecDeque<Step>,
    /// How each step so far ended; `None`: it was skipped.
    ended: Vec<Option<bool>>,
    /// The step that runs, and whether its `Begin` was said.
    running: Option<(u32, bool)>,
    ready: VecDeque<Entry>,
    failed: bool,
}

impl Run {
    pub fn new(batch: Batch) -> Self {
        Run { steps: batch.steps.into(), ended: vec![], running: None, ready: VecDeque::new(), failed: false }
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
            let bounds = stream.bounds(cfg);
            let started = match stream.conn().await {
                Ok(c) => c.start(step.statement, bounds).await.map_err(|e| {
                    stream.after(None, Some(&e));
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
            Ok(Event::Columns(columns)) => begin(&mut self.ready, columns),
            Ok(Event::Rows(rows)) => {
                stream.room -= stream.room.min(rows.iter().flatten().map(|v| v.size()).sum());
                self.ready.extend(rows.into_iter().map(Entry::Row));
            }
            Ok(Event::End(Ok(ran))) => {
                begin(&mut self.ready, vec![]);
                stream.after(Some(&ran), None);
                self.ready.push_back(Entry::End(ran));
                self.ended.push(Some(true));
                self.running = None;
                return;
            }
            Ok(Event::End(Err(e))) => {
                stream.after(None, None);
                self.ready.push_back(Entry::StepError { step, error: e.into() });
                self.ended.push(Some(false));
                self.running = None;
                return;
            }
            Err(e) => {
                stream.after(None, Some(&e));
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
