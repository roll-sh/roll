//! `mysql-engine` behind the traits of [`crate::engine`]: its values and columns in the protocol's
//! terms.

use crate::engine::{self, Database, Field, Interrupt, Sent, Settings, SqlError, Start};
use crate::io::{MUCH_TO_COPY, with};
use crate::peers::Connections;
use crate::results::{Gone, Results};
use futures::future::BoxFuture;
use mysql_engine::{Access, Asleep, Change, ClientOptions, Column, ColumnFlags, Directory, Done, Login, Options, Param, Process, Room, Sink, Sleepers, Status, Sure};
use mysql_proto::response::{self, Column as WireColumn};
use mysql_proto::{Value as Wire, cap, status, ty, value};
use mysql_types::{Charset, Collation, DateTime, Decimal, Error, Kind, Text, Time, Type, Value, Zone};
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

/// The side of its users that a database's engine asks and tells, by the database's id.
pub type Directories = Box<dyn Fn(&str) -> Arc<dyn Directory> + Send + Sync>;

/// roll mysql's databases, all from one store.
pub struct Mysql {
    pub store: Arc<kv_store::Store>,
    /// What the statements of all databases work in, in memory and on disk.
    pub work: Arc<mysql_engine::Work>,
    /// The control plane's side of a database's users.
    pub directory: Directories,
}

/// A loaded database; the control plane's own queries go straight to the engine in it.
pub struct Served(pub Arc<mysql_engine::Engine>);

impl From<Error> for SqlError {
    fn from(e: Error) -> SqlError {
        SqlError { code: e.code, state: e.sqlstate().to_string().into(), own: e.signal.is_some(), message: e.message }
    }
}

impl engine::Engine for Mysql {
    type Database = Served;

    async fn open(&self, id: &str, connections: Arc<Connections>) -> anyhow::Result<Served> {
        Served::open(self.store.clone(), self.work.clone(), format!("mysql/{id}"), connections, (self.directory)(id), false).await
    }

    async fn is_current(&self, _: &str, _: &Served) -> bool {
        true
    }

    fn fits(&self, state: &[u8]) -> Result<(), String> {
        fits(state)
    }
}

/// [`engine::Engine::fits`] of what [`Served`]'s sessions leave.
pub fn fits(state: &[u8]) -> Result<(), String> {
    asleep(state).map_err(|e| format!("its session can't be read: {}", place(&e)))?.fits().map_err(|e| format!("its session has something that this node hasn't: {e}"))
}

impl Served {
    /// Load a tenant of `store`, whose clients' connections here are `connections`. `claim`: whoever had it may still
    /// have it open.
    pub async fn open(store: Arc<kv_store::Store>, work: Arc<mysql_engine::Work>, tenant: String, connections: Arc<Connections>, directory: Arc<dyn Directory>, claim: bool) -> anyhow::Result<Served> {
        let server = Arc::new(Others(connections));
        let options = Options { store, tenant, work, directory: Some(directory), sleepers: Some(server.clone()), room: Some(server) };
        Ok(Served(mysql_engine::Engine::open_claiming(options, claim).await?))
    }
}

/// What the engine asks the server about a database's connections.
struct Others(Arc<Connections>);

impl Sleepers for Others {
    fn list(&self) -> Vec<Process> {
        let read = |(since, a): (Duration, Arc<crate::Asleep>)| {
            let (who, _) = parts(a.state())?;
            let (login, database): (Login, Option<String>) = serde_json::from_slice(who).ok()?;
            Some(Process::asleep(&login, database, since.as_secs()))
        };
        self.0.asleep().into_iter().filter_map(read).collect()
    }

    fn count(&self) -> usize {
        self.0.sleeping()
    }

    fn user(&self, id: u32) -> Option<String> {
        self.0.user(id)
    }

    fn elsewhere(&self) -> bool {
        self.0.elsewhere()
    }

    fn kill(&self, id: u32) {
        self.0.kill(id);
    }
}

impl Room for Others {
    fn hold(&self) -> budget::Hold {
        self.0.hold()
    }

    fn who(&self) -> budget::Who {
        self.0.who()
    }

    fn beyond(&self) -> Option<Arc<dyn Room>> {
        Some(Arc::new(Owners(self.0.clone())))
    }
}

/// The memory of a session of one of the API's users.
struct Owners(Arc<Connections>);

/// So much of it nobody else gets: some thirty small statements.
const FOR_OWNERS: usize = 8 << 20;

impl Room for Owners {
    fn hold(&self) -> budget::Hold {
        self.0.hold_of(&self.who())
    }

    fn who(&self) -> budget::Who {
        self.0.who().with_beyond(FOR_OWNERS)
    }
}

/// A session of so much takes some 10 ms to write down, or to read.
const MUCH_OF_A_SESSION: usize = 4 << 20;

/// A session's state: what the process list shows of it, with its length in front, and the rest, which
/// may be large and is read only to wake it.
pub(crate) fn state(asleep: &Asleep) -> serde_json::Result<Vec<u8>> {
    let mut state = vec![0; 4];
    serde_json::to_writer(&mut state, &(&asleep.login, asleep.database()))?;
    let who = state.len() as u32 - 4;
    state[..4].copy_from_slice(&who.to_le_bytes());
    serde_json::to_writer(&mut state, asleep)?;
    Ok(state)
}

/// What kind of error it is, and where. What it says itself may quote what it stands on: a customer's variable, say.
fn place(e: &serde_json::Error) -> String {
    format!("{:?} error at line {}, column {}", e.classify(), e.line(), e.column())
}

fn asleep(state: &[u8]) -> serde_json::Result<Asleep> {
    serde_json::from_slice(parts(state).map_or(&[][..], |(_, rest)| rest))
}

fn parts(state: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = state.split_first_chunk()?;
    rest.split_at_checked(u32::from_le_bytes(*len) as usize)
}

fn access(start: &Start<'_>) -> Access {
    Access::Account { host: start.host.into(), id: start.account, owners: start.owners }
}

impl Database for Served {
    type Session = Session;

    async fn start(&self, start: Start<'_>) -> Result<Session, SqlError> {
        let on = |flag| start.capabilities & flag != 0;
        let login = Login {
            connection_id: start.connection_id,
            user: start.user.into(),
            host: start.peer.ip().to_string(),
            port: start.peer.port(),
            tls: start.tls.cloned(),
            access: access(&start),
            database: start.schema.map(str::to_string),
            collation: start.charset,
            options: ClientOptions {
                found_rows: on(cap::FOUND_ROWS),
                multi_statements: on(cap::MULTI_STATEMENTS),
                ignore_space: on(cap::IGNORE_SPACE),
                interactive: on(cap::INTERACTIVE),
                local_files: on(cap::LOCAL_FILES),
            },
            attributes: start.attributes.to_vec(),
        };
        Ok(Session::of(self.0.connect(login).await?, &start))
    }

    async fn wake(&self, start: Start<'_>, state: &[u8]) -> Result<Session, SqlError> {
        let asleep = with(state.len(), MUCH_OF_A_SESSION, || asleep(state)).map_err(|e| {
            tracing::error!(error = place(&e), "mysql: a sleeping session can't be read");
            internal("the session couldn't be woken")
        })?;
        Ok(Session::of(self.0.wake(asleep, access(&start)).await?, &start))
    }

    fn unwritten(&self) -> usize {
        self.0.unwritten()
    }

    async fn close(&self) -> anyhow::Result<()> {
        Ok(self.0.close().await?)
    }

    async fn lost(&self) {
        self.0.gone().await
    }
}

fn internal(what: &str) -> SqlError {
    SqlError::new(1105, "HY000", format!("Unknown error: {what}"))
}

pub struct Session(mysql_engine::Session);

impl Session {
    fn of(session: mysql_engine::Session, start: &Start<'_>) -> Session {
        let link = start.link.clone();
        session.killer().ask(move || link.has_closed());
        session.killer().computes(start.runs.clone());
        Session(session)
    }

    fn number(&self, variable: &str) -> Option<u64> {
        self.0.variable(variable)?.parse().ok()
    }

    /// Where the results of the next statement go.
    fn sink<'a, 'c>(&self, out: &'a mut Results<'c>) -> ToClient<'a, 'c> {
        ToClient { out, columns: Vec::new(), status: bits(self.0.status()), local_files: self.0.login().options.local_files }
    }
}

/// What a client sees of the session in every answer.
fn bits(s: Status) -> u16 {
    let bit = |on: bool, bit: u16| if on { bit } else { 0 };
    bit(s.in_transaction, status::IN_TRANS)
        | bit(s.read_only_transaction, status::IN_TRANS_READONLY)
        | bit(s.autocommit, status::AUTOCOMMIT)
        | bit(s.more_results, status::MORE_RESULTS)
        | bit(s.no_backslash_escapes, status::NO_BACKSLASH_ESCAPES)
        | bit(s.no_index_used, status::NO_INDEX_USED)
        | bit(s.out_params, status::PS_OUT_PARAMS)
        | bit(s.no_good_index_used, status::NO_GOOD_INDEX_USED)
}

impl engine::Session for Session {
    fn settings(&self) -> Settings {
        let seconds = |name, otherwise| Duration::from_secs(self.number(name).unwrap_or(otherwise));
        Settings {
            wait_timeout: seconds("wait_timeout", 28_800),
            net_read_timeout: seconds("net_read_timeout", 30),
            net_write_timeout: seconds("net_write_timeout", 60),
            max_allowed_packet: self.number("max_allowed_packet").unwrap_or(64 << 20) as usize,
            status: bits(self.0.status()),
        }
    }

    fn interrupt(&self) -> Interrupt {
        let killer = self.0.killer();
        // (Ending the query alone would end one SLEEP() of several.)
        Arc::new(move || killer.kill_connection())
    }

    fn killed(&self) -> BoxFuture<'static, ()> {
        let killer = self.0.killer();
        Box::pin(async move { killer.until_connection_killed().await })
    }

    fn new_password(&mut self) -> Option<[u8; 32]> {
        self.0.new_password()
    }

    fn traffic(&mut self, received: u64, sent: u64) {
        self.0.traffic(received, sent)
    }

    async fn query(&mut self, sql: &[u8], sent: &Sent, multi: bool, out: &mut Results<'_>) -> Result<(), SqlError> {
        self.0.set_multi_statements(multi);
        let mut sink = self.sink(out);
        Ok(self.0.execute_shared(sent.part(sql), &mut sink).await?)
    }

    async fn prepare(&mut self, sql: &[u8]) -> Result<engine::Prepared, SqlError> {
        let p = self.0.prepare(sql).await?;
        let wire = |all: &[Column]| all.iter().map(wire_column).collect();
        Ok(engine::Prepared { id: p.id, params: wire(&p.params), columns: wire(&p.columns), warnings: p.warnings })
    }

    async fn execute(&mut self, statement: u32, params: &[Wire<'_>], sent: &Sent, out: &mut Results<'_>) -> Result<(), SqlError> {
        let client = self.0.variable("character_set_client").and_then(|n| Charset::by_name(&n).ok()).map_or(Collation::DEFAULT, Collation::default_of);
        let params = params.iter().map(|p| param(*p, client, sent)).collect::<Result<_, _>>()?;
        let mut sink = self.sink(out);
        Ok(self.0.execute_prepared(statement, params, &mut sink).await?)
    }

    fn close(&mut self, statement: u32) {
        self.0.close_prepared(statement);
    }

    async fn use_schema(&mut self, name: &[u8]) -> Result<Vec<response::Change>, SqlError> {
        let name = String::from_utf8_lossy(name);
        self.0.use_database(&name).await?;
        Ok(vec![response::Change::Schema(name.into_owned())])
    }

    /// Without the defaults: the clients that still ask this (old completions) don't show them.
    async fn columns(&mut self, table: &[u8], pattern: &[u8]) -> Result<Vec<Field>, SqlError> {
        let quoted = [&b"SELECT * FROM `"[..], &table.iter().flat_map(|&b| std::iter::repeat_n(b, if b == b'`' { 2 } else { 1 })).collect::<Vec<_>>(), b"` LIMIT 0"].concat();
        let p = self.0.prepare(&quoted).await?;
        self.0.close_prepared(p.id);
        let like = mysql_types::collation::Like::new(if pattern.is_empty() { b"%" } else { pattern }, Some('\\'), Collation::by_name("utf8mb3_general_ci")?);
        Ok(p.columns.iter().filter(|c| like.matches(c.name.as_bytes())).map(|c| (wire_column(c), None)).collect())
    }

    async fn reset(&mut self) -> Result<(), SqlError> {
        Ok(self.0.reset().await?)
    }

    async fn sleep(self) -> Result<Vec<u8>, Self> {
        let asleep = self.0.sleep().map_err(|back| Session(back.1))?;
        // Strings, numbers and lists of them: there is nothing JSON can't hold.
        Ok(with(asleep.size(), MUCH_OF_A_SESSION, || state(&asleep)).unwrap_or_default())
    }

    async fn end(self) {
        self.0.end().await
    }
}

/// A parameter as the engine takes it. What no date or time can be is refused, where MySQL silently
/// takes an empty value for it.
fn param(p: Wire<'_>, client: Collation, sent: &Sent) -> Result<Param, SqlError> {
    let bad = || SqlError::new(1210, "HY000", "Incorrect arguments to mysqld_stmt_execute");
    let fraction = |micros| if micros > 0 { 6 } else { 0 };
    let (value, ty) = match p {
        Wire::Null => (Value::Null, Type::new(Kind::Null)),
        Wire::Int(n) => (Value::Int(n), Type::int(Kind::BigInt, false)),
        Wire::UInt(n) => (Value::UInt(n), Type::int(Kind::BigInt, true)),
        Wire::Float(f) => (Value::Real(f as f64), Type::double()),
        Wire::Double(f) => (Value::Real(f), Type::double()),
        Wire::Decimal(text) => {
            let (d, read) = Decimal::parse(text).ok_or_else(bad)?;
            if read != text.len() {
                return Err(bad());
            }
            let ty = Type::decimal((d.int_digits() + d.scale() as u32).max(1), d.scale());
            (Value::Decimal(d), ty)
        }
        Wire::Text(text) => (Value::Bytes(Text::whole(sent.part(text))), Type::varchar(client.charset().chars(text) as u32, client)),
        Wire::Blob(bytes) => (Value::Bytes(Text::whole(sent.part(bytes))), Type::varchar(bytes.len() as u32, Collation::BINARY)),
        Wire::Date { year, month, day } => {
            if year > 9999 || month > 12 || day > 31 {
                return Err(bad());
            }
            (Value::DateTime(DateTime::date(year, month, day)), Type::new(Kind::Date))
        }
        Wire::DateTime { year, month, day, hour, minute, second, micros } => {
            if year > 9999 || month > 12 || day > 31 || hour > 23 || minute > 59 || second > 59 || micros > 999_999 {
                return Err(bad());
            }
            (Value::DateTime(DateTime { year, month, day, hour, minute, second, micros }), Type::temporal(Kind::DateTime, fraction(micros)))
        }
        Wire::Time { negative, hours, minutes, seconds, micros } => {
            if minutes > 59 || seconds > 59 || micros > 999_999 {
                return Err(bad());
            }
            // Past the end of TIME it stays at the end, as MySQL has it.
            let t = if hours > 838 { Time(if negative { -mysql_types::temporal::MAX_TIME } else { mysql_types::temporal::MAX_TIME }) } else { Time::new(negative, hours, minutes as u32, seconds as u32, micros) };
            (Value::Time(t), Type::temporal(Kind::Time, if hours > 838 { 0 } else { fraction(micros) }))
        }
    };
    Ok(Param { value, ty })
}

fn wire_type(kind: Kind) -> u8 {
    match kind {
        Kind::Null => ty::NULL,
        Kind::TinyInt => ty::TINY,
        Kind::SmallInt => ty::SHORT,
        Kind::MediumInt => ty::INT24,
        Kind::Int => ty::LONG,
        Kind::BigInt => ty::LONGLONG,
        Kind::Decimal => ty::NEWDECIMAL,
        Kind::Float => ty::FLOAT,
        Kind::Double => ty::DOUBLE,
        Kind::Bit => ty::BIT,
        Kind::Year => ty::YEAR,
        Kind::Date => ty::DATE,
        Kind::Time => ty::TIME,
        Kind::DateTime => ty::DATETIME,
        Kind::Timestamp => ty::TIMESTAMP,
        // ENUM and SET are strings that a flag tells apart.
        Kind::Char | Kind::Enum | Kind::Set => ty::STRING,
        Kind::VarChar => ty::VAR_STRING,
        // Every TEXT and BLOB: their length tells which.
        Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText => ty::BLOB,
        Kind::Json => ty::JSON,
        Kind::Geometry => ty::GEOMETRY,
    }
}

fn wire_column(c: &Column) -> WireColumn {
    WireColumn {
        schema: c.schema.clone(),
        table: c.table.clone(),
        org_table: c.org_table.clone(),
        name: c.name.clone(),
        org_name: c.org_name.clone(),
        charset: c.collation,
        length: c.length,
        kind: wire_type(c.ty.kind),
        // A client works NUM out for itself.
        flags: c.flags.0 & !ColumnFlags::NUM,
        decimals: c.decimals,
    }
}

/// One value of a text row.
fn text(o: &mut Vec<u8>, v: &Value, ty: &Type, zone: &Zone) {
    match v {
        Value::Bytes(b) => value::text(o, Some(&b[..])),
        Value::Int(n) => {
            let mut digits = [0; 20];
            let mut rest = &mut digits[..];
            let _ = write!(rest, "{n}");
            let len = 20 - rest.len();
            value::text(o, Some(&digits[..len]));
        }
        v => value::text(o, mysql_types::value::text(v, ty, zone).as_ref().map(|t| &t[..])),
    }
}

/// One value of a binary row; `false` if its type can't hold it.
fn binary(row: &mut value::Row<'_>, v: &Value, ty: &Type, zone: &Zone) -> bool {
    let kind = wire_type(ty.kind);
    let datetime = |d: &DateTime| {
        if ty.kind == Kind::Date {
            Wire::Date { year: d.year, month: d.month, day: d.day }
        } else {
            Wire::DateTime { year: d.year, month: d.month, day: d.day, hour: d.hour, minute: d.minute, second: d.second, micros: d.micros }
        }
    };
    let wire = match v {
        Value::Null => Wire::Null,
        Value::Int(n) => Wire::Int(*n),
        Value::UInt(n) if !matches!(ty.kind, Kind::Enum | Kind::Set | Kind::Bit) => Wire::UInt(*n),
        Value::Real(r) if ty.kind == Kind::Float => Wire::Float(*r as f32),
        Value::Real(r) => Wire::Double(*r),
        Value::DateTime(d) => datetime(d),
        Value::Time(t) => {
            let (negative, hours, minutes, seconds, micros) = t.parts();
            Wire::Time { negative, hours, minutes: minutes as u8, seconds: seconds as u8, micros }
        }
        Value::Bytes(b) => Wire::Blob(b),
        // Text: ENUM, SET, BIT, DECIMAL, JSON.
        v => return mysql_types::value::text(v, ty, zone).is_some_and(|t| row.push(kind, Wire::Blob(&t))),
    };
    row.push(kind, wire)
}

/// The engine's results, on their way to the client.
struct ToClient<'a, 'c> {
    out: &'a mut Results<'c>,
    columns: Vec<Type>,
    status: u16,
    local_files: bool,
}

/// Nobody reads it: the client is gone.
fn gone(_: Gone) -> Error {
    Error::new(1158, "Got an error reading communication packets")
}

impl ToClient<'_, '_> {
    /// `sure`: before any of them goes, it is.
    async fn send(&mut self, rows: &[Vec<Value>], sure: Option<Sure<'_>>) -> mysql_types::Result<()> {
        let heap = |row: &[Value]| row.iter().map(Value::heap_size).sum::<usize>();
        let all: usize = rows.iter().map(|r| heap(r)).sum();
        self.out.given(all);
        for row in rows {
            // A TIMESTAMP comes as a date and time in the session's zone.
            let (columns, zone, as_binary) = (&self.columns, &Zone::utc(), self.out.binary());
            // (Looked at only where there may be such a row.)
            let size = if all < MUCH_TO_COPY { 0 } else { heap(row) };
            with(size, MUCH_TO_COPY, || self.out.row(|o| {
                let mut fits = row.len() == columns.len();
                if as_binary {
                    let mut w = value::Row::new(o, columns.len());
                    fits = fits && row.iter().zip(columns).all(|(v, t)| binary(&mut w, v, t, zone));
                } else {
                    row.iter().zip(columns).for_each(|(v, t)| text(o, v, t, zone));
                }
                if fits { Ok(()) } else { Err(Error::new(1105, "Unknown error: a row doesn't fit its columns")) }
            }))?;
            if let Some(sure) = &sure && self.out.goes() && !sure.is() {
                if self.out.keeps().map_err(gone)? {
                    continue;
                }
                sure.wait().await?;
            }
            self.out.room().await.map_err(gone)?;
        }
        self.out.given(0);
        Ok(())
    }
}

#[async_trait::async_trait]
impl Sink for ToClient<'_, '_> {
    async fn columns(&mut self, columns: &[Column]) -> mysql_types::Result<()> {
        self.columns = columns.iter().map(|c| c.ty.clone()).collect();
        self.out.columns(&columns.iter().map(wire_column).collect::<Vec<_>>(), self.status);
        Ok(())
    }

    async fn rows(&mut self, rows: &[Vec<Value>]) -> mysql_types::Result<()> {
        self.send(rows, None).await
    }

    async fn rows_of(&mut self, rows: &[Vec<Value>], sure: Sure<'_>) -> mysql_types::Result<()> {
        self.send(rows, Some(sure)).await
    }

    async fn done(&mut self, done: &Done) -> mysql_types::Result<()> {
        let changes: Vec<_> = done
            .changes
            .iter()
            .map(|c| match c {
                Change::Schema(name) => response::Change::Schema(name.clone()),
                Change::Variable(name, value) => response::Change::Variable { name: name.clone(), value: value.clone() },
            })
            .collect();
        self.status = bits(done.status);
        self.out.done(&response::Ok { affected: done.affected_rows, last_insert_id: done.last_insert_id, status: self.status, warnings: done.warnings, info: &done.info, changes: &changes });
        self.out.room().await.map_err(gone)
    }

    async fn open_file(&mut self, name: &[u8]) -> mysql_types::Result<()> {
        if !self.local_files {
            return Err(Error::new(3948, "Loading local data is disabled; this must be enabled on both the client and server sides"));
        }
        self.out.open_file(name).await.map_err(gone)
    }

    async fn file_chunk(&mut self) -> mysql_types::Result<Option<Vec<u8>>> {
        Ok(self.out.file_chunk().await.map_err(gone)?.map(|b| b.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql_types::Json;

    /// A table with a column of every type, one row of it, and what MySQL 8.4.13 sent for that row in
    /// both forms of the protocol.
    #[test]
    fn a_row_of_every_type_is_the_real_servers() {
        let int = |k, v: i64| (Type::int(k, false), Value::Int(v));
        let uint = |k, v: u64| (Type::int(k, true), Value::UInt(v));
        let string = |k, collation, s: &str| (Type::string(k, 10, collation), Value::str(s));
        let decimal = |p, s, text: &str| (Type::decimal(p, s), Value::Decimal(Decimal::parse(text.as_bytes()).unwrap().0));
        let at = |micros| DateTime { year: 2024, month: 1, day: 2, hour: 3, minute: 4, second: 5, micros };
        let (utf8, bin) = (Collation::DEFAULT, Collation::BINARY);
        let mut point = vec![0; 4];
        point.extend_from_slice(&[1, 1, 0, 0, 0]);
        [1f64, 2.0].iter().for_each(|f| point.extend_from_slice(&f.to_le_bytes()));
        let row = [
            int(Kind::Int, 1),
            int(Kind::Int, 1),
            int(Kind::Int, 1),
            int(Kind::TinyInt, -1),
            int(Kind::TinyInt, 1),
            uint(Kind::TinyInt, 255),
            int(Kind::SmallInt, -2),
            int(Kind::MediumInt, -3),
            uint(Kind::MediumInt, 4),
            int(Kind::Int, -5),
            (Type { zerofill: true, ..Type::int(Kind::Int, true) }, Value::UInt(6)),
            int(Kind::BigInt, -7),
            uint(Kind::BigInt, u64::MAX),
            (Type::new(Kind::Float), Value::Real(1.5)),
            (Type::double(), Value::Real(2.25)),
            (Type { length: 7, scale: 3, ..Type::new(Kind::Float) }, Value::Real(3.125)),
            decimal(10, 3, "-12.345"),
            decimal(65, 30, "1.500000000000000000000000000000"),
            (Type { length: 12, ..Type::new(Kind::Bit) }, Value::UInt(5)),
            (Type::new(Kind::Year), Value::UInt(2024)),
            (Type::new(Kind::Date), Value::DateTime(DateTime::date(2024, 1, 2))),
            (Type::new(Kind::Time), Value::Time(Time::new(true, 100, 1, 2, 0))),
            (Type::temporal(Kind::Time, 6), Value::Time(Time::new(false, 1, 2, 3, 4))),
            (Type::new(Kind::DateTime), Value::DateTime(at(0))),
            (Type::temporal(Kind::DateTime, 3), Value::DateTime(at(678_000))),
            (Type::new(Kind::Timestamp), Value::DateTime(at(0))),
            (Type::temporal(Kind::Timestamp, 6), Value::DateTime(at(600_000))),
            string(Kind::Char, utf8, "ab"),
            string(Kind::VarChar, utf8, "lat"),
            string(Kind::VarChar, bin, "vb"),
            string(Kind::Char, bin, "bn\0\0"),
            string(Kind::TinyText, bin, "x"),
            string(Kind::Text, bin, "x"),
            string(Kind::MediumText, bin, "x"),
            string(Kind::LongText, bin, "x"),
            string(Kind::TinyText, utf8, "x"),
            string(Kind::Text, utf8, "x"),
            string(Kind::MediumText, utf8, "x"),
            string(Kind::LongText, utf8, "x"),
            (Type::members(Kind::Enum, vec![b"a".to_vec(), b"bcd".to_vec()], utf8), Value::UInt(1)),
            (Type::members(Kind::Set, vec![b"x".to_vec(), b"y".to_vec()], utf8), Value::UInt(3)),
            (Type::new(Kind::Json), Value::Json(Arc::new(Json::parse(r#"{"a":1}"#).unwrap().try_into().unwrap()))),
            (Type::new(Kind::Geometry), Value::bytes(point)),
        ];
        let zone = Zone::utc();
        let mut o = Vec::new();
        row.iter().for_each(|(t, v)| text(&mut o, v, t, &zone));
        assert_eq!(hex::encode(o), TEXT);
        let mut o = Vec::new();
        let mut w = value::Row::new(&mut o, row.len());
        for (t, v) in &row {
            assert!(binary(&mut w, v, t, &zone), "{t:?} {v:?}");
        }
        assert_eq!(hex::encode(o), BINARY);
    }

    const TEXT: &str = "013101310131022d31013103323535022d32022d330134022d350a30303030303030303036022d3714313834343637343430373337303935353136313503312e3504322e323505332e313235072d31322e33343520312e35303030303030303030303030303030303030303030303030303030303002000504323032340a323032342d30312d30320a2d3130303a30313a30320f30313a30323a30332e30303030303413323032342d30312d30322030333a30343a303517323032342d30312d30322030333a30343a30352e36373813323032342d30312d30322030333a30343a30351a323032342d30312d30322030333a30343a30352e363030303030026162036c617402766204626e000001780178017801780178017801780178016103782c79087b2261223a20317d19000000000101000000000000000000f03f0000000000000040";
    const BINARY: &str = "00000000000000010000000100000001000000ff01fffefffdffffff04000000fbffffff06000000f9ffffffffffffffffffffffffffffff0000c03f000000000000024000004840072d31322e33343520312e353030303030303030303030303030303030303030303030303030303030020005e80704e80701020801040000000401020c00000000000102030400000007e80701020304050be807010203040570580a0007e80701020304050be8070102030405c0270900026162036c617402766204626e000001780178017801780178017801780178016103782c79087b2261223a20317d19000000000101000000000000000000f03f0000000000000040";

    /// Between two releases, whichever is the older: a session goes on with all it had, or stays where it is.
    #[test]
    fn a_session_that_has_more_than_this_node_knows_isnt_taken() {
        let slept = |variables: serde_json::Value, user_variables: serde_json::Value| {
            let options = serde_json::json!({ "found_rows": false, "multi_statements": true, "ignore_space": false, "interactive": false, "local_files": false });
            let login = serde_json::json!({ "connection_id": 7, "user": "app", "host": "10.0.0.1", "access": "read_only", "database": "app", "collation": 255, "options": options, "attributes": [] });
            let all = serde_json::json!({ "login": login, "database": "app", "variables": variables, "user_variables": user_variables, "prepared": [], "next_statement": 1, "last_insert_id": 0, "found_rows": 0, "row_count": 0 });
            [&2u32.to_le_bytes()[..], b"[]", all.to_string().as_bytes()].concat()
        };
        let (none, some) = (serde_json::json!([]), serde_json::json!([["n", { "Int": 1 }]]));
        fits(&slept(serde_json::json!({ "autocommit": "OFF", "sql_mode": "ANSI_QUOTES" }), some)).unwrap();
        let why = fits(&slept(serde_json::json!({ "autocommit": "OFF", "of_a_later_release": "1" }), none)).unwrap_err();
        assert!(why.contains("of_a_later_release"), "{why}");
        let why = fits(&slept(serde_json::json!({}), serde_json::json!([["n", { "Their secret": 1 }]]))).unwrap_err();
        assert!(why.contains("Data error at line 1, column ") && !why.contains("secret"), "it's for a log: {why}");
    }

    #[test]
    fn a_parameter_is_a_value_or_refused() {
        let p = |v| param(v, Collation::DEFAULT, &Sent::default()).map(|p| p.value);
        assert_eq!(p(Wire::Decimal(b"12.50")), Ok(Value::Decimal(Decimal::parse(b"12.50").unwrap().0)));
        assert_eq!(p(Wire::Time { negative: true, hours: 145, minutes: 2, seconds: 3, micros: 0 }), Ok(Value::Time(Time::new(true, 145, 2, 3, 0))));
        // 100 days are the end of TIME, as MySQL answers.
        assert_eq!(p(Wire::Time { negative: false, hours: 2401, minutes: 2, seconds: 3, micros: 0 }), Ok(Value::Time(Time::new(false, 838, 59, 59, 0))));
        assert_eq!(p(Wire::Date { year: 2024, month: 2, day: 30 }), Ok(Value::DateTime(DateTime::date(2024, 2, 30))));
        for bad in [
            Wire::Decimal(b"abc"),
            Wire::Decimal(b"1.5x"),
            Wire::Date { year: 2024, month: 13, day: 1 },
            Wire::DateTime { year: 2024, month: 1, day: 2, hour: 25, minute: 0, second: 0, micros: 0 },
            Wire::Time { negative: false, hours: 1, minutes: 61, seconds: 3, micros: 0 },
        ] {
            assert_eq!(p(bad).unwrap_err().code, 1210, "{bad:?}");
        }
    }
}
