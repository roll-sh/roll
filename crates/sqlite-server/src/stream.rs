//! A stream: what Hrana calls a connection. It has one of the database's while it needs it.

use crate::hrana::{Sql, Stored};
use crate::{Caller, Config, Refused};
use sqlite_worker::{Answer, Bounds, Budget, Conn, Counts, Error, Event, Hold, Ran, SqlError, Statement, Told, Value, row_size};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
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
    /// What `last_insert_rowid()` and the like said when it gave its last connection back: they say it on the next one too.
    counts: Counts,
    /// What all the connections it had read or wrote, until it's stored. They write it there themselves.
    told: Told,
    /// Under which lease its connections were made since it last had none and nothing left to tell ([`crate::Database::lease`]), and whether that is over.
    lease: Option<i64>,
    moved: bool,
    /// Since when it holds the write lock.
    writing: Option<Instant>,
    /// It lost its connection, and maybe a transaction: nothing runs on it any more, for it would run outside of that transaction.
    dead: Option<Failure>,
    /// How much the answers of the request being served may still take, and until when it may run.
    room: usize,
    until: Instant,
    /// How much later that may still become, for what the database stood still while others had their turn.
    later: Duration,
    pub last_used: Instant,
    memory: Arc<Budget>,
    /// Its place among the streams of its database.
    _place: Option<Hold>,
}

impl Stream {
    pub fn new(caller: Caller, memory: Arc<Budget>, place: Option<Hold>) -> Self {
        let now = Instant::now();
        Stream { caller, stored: Stored::default(), conn: None, counts: Counts::default(), told: Told::default(), lease: None, moved: false, writing: None, dead: None, room: 0, until: now, later: Duration::ZERO, last_used: now, memory, _place: place }
    }

    /// The same, for a client whose last one, which left nothing else behind, had come to these counts.
    pub fn go_on_from(mut self, counts: Counts) -> Self {
        self.counts = counts;
        self
    }

    /// Before each request of a client, whose answer may take so much.
    pub fn begin(&mut self, room: usize, cfg: &Config) {
        self.told.begin();
        self.go_on(room, cfg);
    }

    /// The same for one that goes on with what an earlier one began: a cursor.
    pub fn go_on(&mut self, room: usize, cfg: &Config) {
        (self.until, self.later) = (Instant::now() + cfg.request_time, cfg.request_time);
        self.restore(room);
    }

    /// Nothing of its answers since there was so much room is kept: the rest has it again.
    pub fn restore(&mut self, room: usize) {
        self.room = room;
        if let Some(conn) = &mut self.conn {
            conn.rest();
        }
    }

    /// So much of the answer was written: the rest has what's left.
    pub fn wrote(&mut self, n: usize) {
        self.room = self.room.saturating_sub(n);
    }

    /// Keep SQL for its client.
    pub fn store(&mut self, id: i32, sql: Sql) -> Result<(), Failure> {
        self.stored.put(id, sql, &self.memory, &self.caller.who())
    }

    pub fn room(&self) -> usize {
        self.room
    }

    pub fn autocommit(&self) -> bool {
        self.conn.as_ref().is_none_or(|c| c.state().autocommit)
    }

    /// The database is another node's now: its client has to connect again.
    pub fn moved(&self) -> bool {
        self.moved
    }

    /// Whether this node had the database all the time since the stream's first connection. If not, nothing it read may be told.
    fn here(&mut self) -> Result<(), Failure> {
        if self.lease.is_none_or(|lease| self.caller.database.lease() == Some(lease)) {
            return Ok(());
        }
        let e = Failure::from(Refused::uncertain("the database moved to another node while this ran: it may have been done or not. Connect again, and look before you do it again"));
        (self.conn, self.writing, self.moved, self.dead) = (None, None, true, Some(e.clone()));
        Err(e)
    }

    /// An error for its client. Once something of the request was committed, none says that nothing was done, or to try again: whoever
    /// does all of it again would do that twice. (Every error of a stream's requests and of a batch's steps goes through here.)
    pub fn failed(&self, e: Failure) -> Failure {
        if self.told.committed() && matches!(e.code, "busy" | "unavailable") {
            return Failure::new("NOT_RUN", "this wasn't run, because too much is in progress or the database can't be reached. What was committed before it in the same request is kept: don't send that again");
        }
        e
    }

    pub fn dead(&self) -> bool {
        self.dead.is_some()
    }

    /// Whether it keeps the database awake.
    pub fn awake(&self) -> bool {
        self.conn.is_some()
    }

    /// Its connection has temporary tables, or settings of its client's (PRAGMA). SQLite's authorizer sees each.
    fn session(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| c.state().session)
    }

    /// Whether a new one that goes on from its [`counts`](Self::counts) is no different from it: it has no transaction open, no
    /// temporary tables, settings or stored SQL, and lost none.
    pub fn renews(&self) -> bool {
        self.dead.is_none() && self.autocommit() && !self.session() && self.stored.is_empty()
    }

    pub fn counts(&self) -> Counts {
        self.conn.as_ref().map_or(self.counts, |c| c.state().counts)
    }

    /// When it's to be given up if its client says nothing until then.
    pub fn expires(&self, cfg: &Config) -> Instant {
        match self.writing {
            Some(since) => (self.last_used + cfg.writer_idle).min(since + cfg.writer_time),
            None => self.last_used + cfg.stream_idle,
        }
    }

    /// Give the connection back while its client asks for nothing: all it told is stored and sent, so the next connection may be of
    /// another lease.
    pub fn pause(&mut self) {
        self.expire();
        self.lease = None;
    }

    /// Give the connection back. A transaction that was open is rolled back, and the client is told, as it is when something else goes
    /// with the connection that the next one wouldn't have.
    pub fn expire(&mut self) {
        if !self.autocommit() {
            self.dead = Some(Failure::new("TRANSACTION_CLOSED", "the transaction was rolled back: its client was away for too long, or it held the write lock for too long"));
        } else if self.session() {
            self.dead = Some(Failure::new("STREAM_EXPIRED", "the stream's client was away for too long, and its temporary tables and settings (PRAGMA) are gone: this wasn't run. Connect again, and make them again"));
        }
        self.counts = self.counts();
        self.conn = None;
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
        // (The write lock's time is others': it doesn't become longer.)
        let later = self.writing.map_or(self.later, |since| self.later.min((since + cfg.writer_time).saturating_duration_since(until)));
        if let Some(why) = &self.dead {
            return Err(why.clone());
        }
        if now >= self.until {
            return Err(Failure::new("REQUEST_TIMEOUT", format!("the request ran for {} s, and this wasn't run any more: send less at once", cfg.request_time.as_secs())));
        }
        if self.conn.is_none() {
            match connect(&self.caller, &self.told).await {
                Ok(mut c) => {
                    c.go_on_from(self.counts);
                    self.conn = Some(c);
                    self.lease = self.lease.or(Some(self.caller.database.lease().unwrap_or(-1)));
                    self.here()?;
                }
                Err(e) => {
                    (self.moved, self.dead) = (e.elsewhere, Some(closed()));
                    return Err(e.into());
                }
            }
        }
        let bounds = Bounds { read_only: self.caller.read_only, time_ms: until.saturating_duration_since(now).as_millis() as u64, answer_bytes: self.room as u64, truncate: false };
        // (What it runs may take the write lock at once.)
        self.last_used = now;
        let conn = self.conn.as_mut().expect("just set");
        conn.may_wait(later);
        Ok((conn, bounds))
    }

    /// After each statement, however it ended.
    fn after(&mut self, error: Option<&Error>) {
        if let Some(e) = error
            && !matches!(e, Error::Sql(_))
        {
            self.conn = None;
            self.dead = Some(closed());
        }
        // (What it stood still for others' turns isn't the request's.)
        let waited = self.conn.as_mut().map_or(Duration::ZERO, Conn::waited);
        (self.until, self.later) = (self.until + waited, self.later.saturating_sub(waited));
        let writing = self.conn.as_ref().is_some_and(|c| c.state().writing);
        self.writing = if writing { self.writing.or(Some(self.last_used)) } else { None };
        self.last_used = Instant::now();
    }

    pub async fn execute(&mut self, statement: Statement, cfg: &Config) -> Result<Answer, Failure> {
        let (conn, bounds) = self.ready(cfg).await?;
        let r = conn.execute(statement, bounds).await;
        self.after(r.as_ref().err());
        self.wrote(STEP + r.as_ref().map_or(0, |a| a.hold.as_ref().map_or(0, Hold::size)));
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

    /// Returns once all it told is stored. Before every answer to a client, and every piece of one.
    pub async fn settle(&mut self) -> Result<(), Failure> {
        if let Some(conn) = &mut self.conn {
            conn.rest();
        }
        if let Err(e) = self.told.settle().await {
            // Whether its last commits are stored is unknown: nothing goes on from them.
            (self.conn, self.told) = (None, Told::default());
            let e = Failure::from(e);
            self.dead = Some(e.clone());
            return Err(e);
        }
        // (Last: what was read while the lease was good is true until then.)
        self.here()?;
        if self.conn.is_none() {
            self.lease = None;
        }
        Ok(())
    }
}

/// What a stream says once it has lost its connection. (Why was said to the request that lost it, and what is known of a transaction
/// it had open: a COMMIT may have been on its way.)
fn closed() -> Failure {
    Failure::new("STREAM_CLOSED", "an earlier error closed the stream, and this wasn't run. If a transaction was open, only that error says what became of it")
}

/// A connection of the caller's database, which is woken if it sleeps.
async fn connect(caller: &Caller, told: &Told) -> Result<Conn, Refused> {
    match caller.database.open().await?.connect_for(told).await {
        // It was closed under everybody in between: restored, or gone to another node.
        Err(Error::Closed) => Ok(caller.database.open().await?.connect_for(told).await?),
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

/// What a batch says, in order. What has a size comes with what counts it.
#[derive(Debug)]
pub enum Entry {
    Begin { step: u32, columns: Vec<sqlite_worker::Column>, held: Option<Hold> },
    Row(Vec<sqlite_worker::Value>, Hold),
    End(Ran),
    StepError { step: u32, error: Failure },
    /// The batch can't go on: the step that would have been next, or that ran, has this error, and nothing after it runs.
    Error(Failure),
}

impl Entry {
    pub fn held(self) -> Option<Hold> {
        match self {
            Entry::Begin { held, .. } => held,
            Entry::Row(_, held) => Some(held),
            _ => None,
        }
    }
}

/// Two holds, or one, as one.
pub fn both(a: Option<Hold>, b: Option<Hold>) -> Option<Hold> {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            a.join(b);
            Some(a)
        }
        (a, b) => a.or(b),
    }
}

/// Whether SQL is a SELECT for certain. (After WITH it may also write.)
fn selects(sql: &str) -> bool {
    let begins = |word: &str| sql.trim_start().get(..word.len()).is_some_and(|w| w.eq_ignore_ascii_case(word));
    let writes = || ["insert", "update", "delete", "replace"].iter().any(|w| sql.as_bytes().windows(w.len()).any(|s| s.eq_ignore_ascii_case(w.as_bytes())));
    begins("select") || begins("with") && !writes()
}

/// What the result of a step takes besides its rows.
const STEP: usize = 256;

/// A batch that runs as its entries are read.
pub struct Run {
    steps: VecDeque<Step>,
    /// How each step so far ended; `None`: it was skipped.
    ended: Vec<Option<bool>>,
    /// The step that runs, and whether its `Begin` was said.
    running: Option<(u32, bool)>,
    ready: VecDeque<Entry>,
    failed: bool,
    only_reads: bool,
}

impl Run {
    pub fn new(batch: Batch) -> Self {
        Run { only_reads: batch.steps.iter().all(|s| selects(&s.asked.sql)), steps: batch.steps.into(), ended: vec![], running: None, ready: VecDeque::new(), failed: false }
    }

    /// Its steps, before it runs.
    pub fn steps(&self) -> usize {
        self.steps.len()
    }

    /// Whether all of it are SELECTs, so that it leaves its stream as it was.
    pub fn only_reads(&self) -> bool {
        self.only_reads
    }

    /// The step that failed, if the batch ended before its last one.
    pub fn failed(&self) -> Option<usize> {
        self.failed.then_some(self.ended.len())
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
            if stream.room() == 0 {
                self.fail(Failure::new("SQLITE_TOOBIG", format!("the answer is larger than {} MB: this wasn't run, nor anything after it. A transaction that was open is rolled back", cfg.answer_bytes >> 20)));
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
                Err(e) => self.fail(stream.failed(e)),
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
        let begin = |ready: &mut VecDeque<Entry>, columns, held| {
            if !begun {
                ready.push_back(Entry::Begin { step, columns, held });
            }
        };
        match event {
            Ok(Event::Columns(columns, held)) => {
                stream.wrote(held.size());
                begin(&mut self.ready, columns, Some(held));
            }
            Ok(Event::Rows(rows, mut held)) => {
                stream.wrote(held.size());
                self.ready.extend(rows.into_iter().map(|row| {
                    let its = held.split(row_size(&row));
                    Entry::Row(row, its)
                }));
            }
            Ok(Event::End(Ok(ran))) => {
                begin(&mut self.ready, vec![], None);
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
                return self.fail(stream.failed(e.into()));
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
