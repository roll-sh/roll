//! `query`'s SQL (docs/mysql/http-api.md): a session of its own for each request, and its results
//! as JSON has them.

use crate::sql::{Answer, Column, Params, Query, Rows, Statement, Value as Out, Warning, refused};
use budget::cores::{Gate, Runs, Timed};
use mysql_engine::{Access, Done, Engine, Login, Param, Session, Sink};
use mysql_types::{Collation, Error, Kind, Type, Value, Zone};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_control::Result;

/// The rows of all of a query's results together; those after it are left out.
pub const ANSWER_BYTES: usize = 8 << 20;
/// For all of a query's statements together.
pub const TIME: Duration = Duration::from_secs(30);
/// How long what was stopped has to say what became of it: a commit on its way is waited for.
const SETTLES: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
pub(crate) const MOVING: &str = "the database is moving to another node; try again";

/// `moved`: resolves when the database can't stay here any longer.
pub(crate) async fn run(engine: &Arc<Engine>, runs: Arc<Runs>, q: Query, moved: impl Future<Output = ()>) -> Result<Answer> {
    let began = Instant::now();
    let login = Login {
        connection_id: u32::from_le_bytes(roll_crypto::random_array()) >> 1 | 1,
        user: mysql_engine::ROLL.into(),
        host: "localhost".into(),
        access: match q {
            Query { read_only: true, .. } => Access::ReadOnly,
            Query { accounts: true, .. } => Access::Full,
            _ => Access::Data,
        },
        database: q.schema.clone(),
        collation: Collation::DEFAULT.id(),
        ..Default::default()
    };
    let mut session = engine.connect(login).await.map_err(|e| match e.code {
        // (Nothing ran.)
        1053 => tenant_control::Error::Busy(MOVING.into()),
        _ => refused(e.message.clone(), e.code, e.sqlstate(), 0),
    })?;
    let killer = session.killer();
    // It shares the node's cores as a client's statements do.
    killer.computes(runs.clone());
    let work = Box::pin(async {
        let results = all(&mut session, &q).await;
        // Rolls back what an error left open.
        session.end().await;
        results
    });
    let mut work = Timed::new(&runs, None, Gate::new(&runs, work));
    let (results, stopped) = tokio::select! {
        results = &mut work => (results, None),
        stopped = async {
            tokio::select! {
                () = tokio::time::sleep(TIME) => Stopped::Late,
                () = moved => Stopped::Moved,
            }
        } => {
            // Not dropped: a commit may have begun, and then its outcome is the answer. No other begins.
            killer.kill_connection();
            let results = tokio::time::timeout(SETTLES, &mut work).await;
            (results.unwrap_or_else(|_| Err(Failed(0, Error::new(1053, UNSURE)))), Some(stopped))
        }
    };
    let results = results.map_err(|e| failed(&q, e, stopped))?;
    Ok(Answer { results, ms: began.elapsed().as_secs_f64() * 1e3 })
}

/// Why a query was stopped.
#[derive(Clone, Copy)]
enum Stopped {
    Late,
    Moved,
}

/// The statement that failed, and how.
struct Failed(usize, Error);

const UNSURE: &str = "the database moved to another node or its storage didn't answer, and what was just being committed may or may not be stored: look before you send it again";

fn failed(q: &Query, Failed(statement, e): Failed, stopped: Option<Stopped>) -> tenant_control::Error {
    use tenant_control::Error::{Busy, Uncertain};
    // Whether it commits once, at its end. (A CALL or DDL can have done so before it was stopped.)
    let undone = q.read_only || q.statements.iter().all(|s| starts(&s.sql, &["INSERT", "REPLACE", "UPDATE", "DELETE"]) || only_reads(&s.sql));
    match (e.code, stopped) {
        (1053, Some(Stopped::Late)) if q.read_only => late(statement),
        (1053, _) if q.read_only => Busy(MOVING.into()),
        (1053, _) => Uncertain(UNSURE.into()),
        (1317 | 1927, Some(Stopped::Late)) => late(statement),
        (1317 | 1927, Some(Stopped::Moved)) if undone => Busy(MOVING.into()),
        (1317 | 1927, Some(Stopped::Moved)) => Uncertain(UNSURE.into()),
        _ => refused(e.message.clone(), e.code, e.sqlstate(), statement),
    }
}

fn late(statement: usize) -> tenant_control::Error {
    refused("Query execution was interrupted, maximum statement execution time exceeded", 3024, "HY000", statement)
}

async fn all(session: &mut Session, q: &Query) -> Result<Vec<Rows>, Failed> {
    let together = q.statements.len() > 1;
    let mut left = ANSWER_BYTES;
    let mut results = Vec::with_capacity(q.statements.len());
    if together {
        let begin = if q.read_only { "START TRANSACTION READ ONLY" } else { "START TRANSACTION" };
        one(session, &Statement::new(begin), &mut left).await.map_err(|e| Failed(0, e))?;
    }
    for (n, s) in q.statements.iter().enumerate() {
        results.push(one(session, s, &mut left).await.map_err(|e| Failed(n, e))?);
    }
    if together {
        one(session, &Statement::new("COMMIT"), &mut left).await.map_err(|e| Failed(q.statements.len() - 1, e))?;
    }
    Ok(results)
}

/// Run a statement; `left` is how much its rows may take.
async fn one(session: &mut Session, s: &Statement, left: &mut usize) -> mysql_types::Result<Rows> {
    let mut to = Collected {
        rows: Rows::default(),
        types: Vec::new(),
        left,
        only_reads: only_reads(&s.sql),
        results: 0,
        warnings: 0,
    };
    let before = session.used();
    let ran = match &s.params {
        Params::Positions(p) if p.is_empty() => session.execute(s.sql.as_bytes(), &mut to).await,
        Params::Positions(p) => {
            let params = p.iter().map(param).collect::<mysql_types::Result<_>>()?;
            let id = session.prepare(s.sql.as_bytes()).await?.id;
            let ran = session.execute_prepared(id, params, &mut to).await;
            session.close_prepared(id);
            ran
        }
        Params::Names(_) => Err(Error::new(1210, "Incorrect arguments to EXECUTE")),
    };
    let (mut rows, warnings, stopped) = (to.rows, to.warnings, to.only_reads);
    if let Err(e) = ran
        && !(rows.truncated && stopped && e.code != 1053)
    {
        return Err(e);
    }
    let now = session.used();
    (rows.rows_read, rows.rows_written) = ((now.rows_read - before.rows_read) as i64, (now.rows_written - before.rows_written) as i64);
    if warnings > 0 {
        let mut room = 1 << 20;
        // (The statement is done, and maybe stored: that its warnings can't be had doesn't undo it.)
        if let Ok(shown) = Box::pin(one(session, &Statement::new("SHOW WARNINGS"), &mut room)).await {
            rows.warnings = shown.rows.into_iter().filter_map(warning).collect();
        }
    }
    Ok(rows)
}

fn warning(row: Vec<Out>) -> Option<Warning> {
    let [Out::Text(level), Out::Integer(errno), Out::Text(message)] = <[Out; 3]>::try_from(row).ok()? else { return None };
    let level = match level.as_str() {
        "Note" => "Note",
        "Error" => "Error",
        _ => "Warning",
    };
    Some(Warning { level, errno: errno.try_into().ok()?, message })
}

/// Whether stopping it half way leaves nothing undone.
fn only_reads(sql: &str) -> bool {
    sql.trim_start().starts_with('(') || starts(sql, &["SELECT", "WITH", "TABLE", "VALUES", "SHOW"])
}

fn starts(sql: &str, with: &[&str]) -> bool {
    let word: String = sql.trim_start().chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    with.iter().any(|w| word.eq_ignore_ascii_case(w))
}

/// A statement's first result. (Only CALL has more of them.)
struct Collected<'a> {
    rows: Rows,
    types: Vec<Type>,
    left: &'a mut usize,
    only_reads: bool,
    results: usize,
    warnings: u16,
}

#[async_trait::async_trait]
impl Sink for Collected<'_> {
    async fn columns(&mut self, columns: &[mysql_engine::Column]) -> mysql_types::Result<()> {
        self.results += 1;
        if self.results == 1 {
            self.rows.columns = columns.iter().map(|c| Column { name: c.name.clone(), kind: c.ty.sql() }).collect();
            self.types = columns.iter().map(|c| c.ty.clone()).collect();
        }
        Ok(())
    }

    async fn rows(&mut self, rows: &[Vec<Value>]) -> mysql_types::Result<()> {
        if self.results > 1 {
            return Ok(());
        }
        for row in rows {
            if !self.rows.truncated {
                let row: Vec<Out> = row.iter().zip(&self.types).map(|(v, t)| out(v, t)).collect();
                let size = row.iter().map(size).sum();
                match self.left.checked_sub(size) {
                    Some(left) => {
                        *self.left = left;
                        self.rows.rows.push(row);
                    }
                    None => self.rows.truncated = true,
                }
            }
            if self.rows.truncated && self.only_reads {
                return Err(Error::new(1317, "Query execution was interrupted"));
            }
        }
        Ok(())
    }

    async fn done(&mut self, done: &Done) -> mysql_types::Result<()> {
        self.rows.affected_rows += done.affected_rows as i64;
        if done.last_insert_id > 0 {
            self.rows.last_insert_id = Some(done.last_insert_id.to_string());
        }
        self.warnings = done.warnings;
        Ok(())
    }
}

/// About what a value takes in the answer.
fn size(v: &Out) -> usize {
    8 + match v {
        Out::Text(t) => t.len(),
        Out::Blob(b) => b.len() * 4 / 3,
        _ => 8,
    }
}

fn out(v: &Value, ty: &Type) -> Out {
    // (A TIMESTAMP comes as a date and time in the session's zone already.)
    let zone = &Zone::utc();
    let bytes = matches!(ty.kind, Kind::Bit | Kind::Geometry) || ty.is_binary();
    match v {
        Value::Null => Out::Null,
        Value::Int(n) => Out::Integer((*n).into()),
        Value::UInt(n) if !matches!(ty.kind, Kind::Enum | Kind::Set | Kind::Bit) => Out::Integer((*n).into()),
        // As many digits as a client is shown.
        Value::Real(r) => Out::Real(mysql_types::value::text(v, ty, zone).and_then(|t| std::str::from_utf8(&t).ok()?.parse().ok()).unwrap_or(*r)),
        v => {
            let text = mysql_types::value::text(v, ty, zone).unwrap_or_default();
            if bytes { Out::Blob(text.to_vec()) } else { Out::Text(String::from_utf8_lossy(&text).into_owned()) }
        }
    }
}

fn param(v: &Out) -> mysql_types::Result<Param> {
    let (value, ty) = match v {
        Out::Null => (Value::Null, Type::new(Kind::Null)),
        Out::Integer(n) => match (i64::try_from(*n), u64::try_from(*n)) {
            (Ok(n), _) => (Value::Int(n), Type::int(Kind::BigInt, false)),
            (_, Ok(n)) => (Value::UInt(n), Type::int(Kind::BigInt, true)),
            _ => return Err(Error::new(1264, "Out of range value for a parameter")),
        },
        Out::Real(r) => (Value::Real(*r), Type::double()),
        Out::Text(t) => (Value::str(t), Type::varchar(t.chars().count() as u32, Collation::DEFAULT)),
        Out::Blob(b) => (Value::bytes(b.clone()), Type::varchar(b.len() as u32, Collation::BINARY)),
    };
    Ok(Param { value, ty })
}

#[cfg(test)]
#[path = "../../tenant-log/tests/common/mod.rs"]
mod bucket;

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

    use tenant_control::Error::{Busy, Uncertain};
    use mysql_types::{DateTime, Decimal};

    fn done() -> Done {
        Done { affected_rows: 0, warnings: 0, ..Default::default() }
    }

    fn column(name: &str, ty: Type) -> mysql_engine::Column {
        mysql_engine::Column { schema: String::new(), table: String::new(), org_table: String::new(), name: name.into(), org_name: String::new(), ty, length: 0, collation: 63, decimals: 0, flags: Default::default() }
    }

    fn collected(left: &mut usize, only_reads: bool) -> Collected<'_> {
        Collected { rows: Rows::default(), types: vec![], left, only_reads, results: 0, warnings: 0 }
    }

    /// docs/mysql/http-api.md, "SQL values".
    #[tokio::test]
    async fn values_come_as_the_contract_says() {
        let utf8 = Collation::DEFAULT;
        let row = [
            ("n", Type::int(Kind::Int, false), Value::Null),
            ("big", Type::int(Kind::BigInt, true), Value::UInt(u64::MAX)),
            ("f", Type::new(Kind::Float), Value::Real(0.1f32 as f64)),
            ("price", Type::decimal(10, 2), Value::Decimal(Decimal::parse(b"19.90").unwrap().0)),
            ("s", Type::varchar(10, utf8), Value::str("é")),
            ("e", Type::members(Kind::Enum, vec![b"a".to_vec(), b"bcd".to_vec()], utf8), Value::UInt(2)),
            ("at", Type::temporal(Kind::DateTime, 6), Value::DateTime(DateTime { year: 2026, month: 12, day: 26, hour: 9, minute: 30, second: 0, micros: 0 })),
            ("bits", Type { length: 12, ..Type::new(Kind::Bit) }, Value::UInt(5)),
            ("blob", Type::varchar(10, Collation::BINARY), Value::bytes(vec![0u8, 255])),
        ];
        let mut left = ANSWER_BYTES;
        let mut to = collected(&mut left, true);
        to.columns(&row.iter().map(|(n, t, _)| column(n, t.clone())).collect::<Vec<_>>()).await.unwrap();
        to.rows(&[row.iter().map(|r| r.2.clone()).collect()]).await.unwrap();
        to.done(&Done { last_insert_id: 7, ..done() }).await.unwrap();
        assert_eq!(
            serde_json::to_string(&to.rows.rows[0]).unwrap(),
            r#"[null,{"integer":"18446744073709551615"},0.1,"19.90","é","bcd","2026-12-26 09:30:00.000000",{"blob":"AAU="},{"blob":"AP8="}]"#
        );
        assert_eq!((to.rows.columns[1].kind.as_str(), to.rows.last_insert_id.as_deref()), ("bigint unsigned", Some("7")));
    }

    #[tokio::test]
    async fn a_long_answer_is_cut_and_only_a_statement_that_reads_is_stopped() {
        assert!(only_reads(" select 1") && only_reads("(SELECT 1)") && !only_reads("CALL p()") && !only_reads("/* x */ CALL p()"));
        let rows = vec![vec![Value::str(&"x".repeat(92))]; 5];
        for only_reads in [true, false] {
            let mut left = 250;
            let mut to = collected(&mut left, only_reads);
            to.columns(&[column("s", Type::varchar(100, Collation::DEFAULT))]).await.unwrap();
            assert_eq!(to.rows(&rows).await.is_err(), only_reads);
            assert_eq!((to.rows.rows.len(), to.rows.truncated), (2, true));
        }
    }

    #[test]
    fn a_number_no_integer_holds_is_refused() {
        assert_eq!(param(&Out::Integer(u64::MAX.into())).unwrap().value, Value::UInt(u64::MAX));
        assert_eq!(param(&Out::Integer(i128::from(u64::MAX) + 1)).unwrap_err().code, 1264);
    }

    /// "Try again" is only said of what isn't stored: whoever does it would have their row twice.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_database_that_moves_waits_for_a_commit_and_never_says_try_again_of_one() {
        let bucket = bucket::Bucket::new(1, Default::default());
        let log = tenant_log::Log::start("test", bucket.objects(), bucket::quick()).await.unwrap();
        let store = kv_store::Store::new(log, Default::default()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(dir.path())).unwrap();
        let options = mysql_engine::Options { store, tenant: "mysql/my-test".into(), work, directory: None, sleepers: None, room: None };
        Engine::create(&options, crate::SCHEMA, Duration::from_secs(60)).await.unwrap();
        let engine = Engine::open(options).await.unwrap();
        let query = |sql: &str| Query { statements: vec![Statement::new(sql)], read_only: false, accounts: false, schema: Some(crate::SCHEMA.into()) };
        let cores = budget::cores::Cores::new(1);
        let runs = || cores.runs(&budget::Who::new("o", "mysql/my-test"));
        let soon = || tokio::time::sleep(Duration::from_millis(300));
        let rows = async || run(&engine, runs(), query("SELECT a FROM t"), std::future::pending()).await.unwrap().results.remove(0).rows.len();
        run(&engine, runs(), query("CREATE TABLE t (a INT)"), std::future::pending()).await.unwrap();

        // Stopped before it committed: nothing of it is there.
        let r = run(&engine, runs(), query("INSERT INTO t SELECT SLEEP(30)"), soon()).await;
        assert!(matches!(r, Err(Busy(_))), "{:?}", r.err());
        assert_eq!(rows().await, 0);

        // Its commit is on its way: it is waited for.
        bucket.hold(Some(""));
        let (r, ()) = tokio::join!(run(&engine, runs(), query("INSERT INTO t VALUES (1)"), soon()), async {
            tokio::time::sleep(Duration::from_millis(900)).await;
            bucket.hold(None);
        });
        assert_eq!(r.unwrap().results[0].affected_rows, 1);
        assert_eq!(rows().await, 1);

        // Nobody can tell what became of it.
        bucket.hold(Some(""));
        let r = run(&engine, runs(), query("INSERT INTO t VALUES (2)"), soon()).await;
        assert!(matches!(r, Err(Uncertain(_))), "{:?}", r.err());
        bucket.hold(None);
    }
}
