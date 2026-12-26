//! `query`'s SQL (docs/mysql/http-api.md): a session of its own for each request, and its results
//! as JSON has them.

use crate::sql::{Answer, Column, Params, Query, Rows, Statement, Value as Out, Warning, refused};
use mysql_engine::{Access, Done, Engine, Login, Param, Session, Sink};
use mysql_types::{Collation, Error, Kind, Type, Value, Zone};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_control::Result;

/// The rows of all of a query's results together; those after it are left out.
pub const ANSWER_BYTES: usize = 8 << 20;
/// For all of a query's statements together.
pub const TIME: Duration = Duration::from_secs(30);

pub(crate) async fn run(engine: &Arc<Engine>, q: Query) -> Result<Answer> {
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
    let mut session = engine.connect(login).await.map_err(|e| sql(e, 0))?;
    let results = all(&mut session, &q).await;
    // Rolls back what an error left open.
    session.end().await;
    Ok(Answer { results: results?, ms: began.elapsed().as_secs_f64() * 1e3 })
}

fn sql(e: Error, statement: usize) -> tenant_control::Error {
    refused(e.message.clone(), e.code, e.sqlstate(), statement)
}

async fn all(session: &mut Session, q: &Query) -> Result<Vec<Rows>> {
    let until = tokio::time::Instant::now() + TIME;
    let together = q.statements.len() > 1;
    let mut left = ANSWER_BYTES;
    let mut results = Vec::with_capacity(q.statements.len());
    if together {
        let begin = if q.read_only { "START TRANSACTION READ ONLY" } else { "START TRANSACTION" };
        one(session, &Statement::new(begin), &mut left).await.map_err(|e| sql(e, 0))?;
    }
    for (n, s) in q.statements.iter().enumerate() {
        // Dropped, a statement is over and rolled back.
        let ran = tokio::time::timeout_at(until, one(session, s, &mut left)).await;
        let ran = ran.unwrap_or_else(|_| Err(Error::new(3024, "Query execution was interrupted, maximum statement execution time exceeded")));
        results.push(ran.map_err(|e| sql(e, n))?);
    }
    if together {
        one(session, &Statement::new("COMMIT"), &mut left).await.map_err(|e| sql(e, q.statements.len() - 1))?;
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
        && !(rows.truncated && stopped)
    {
        return Err(e);
    }
    let now = session.used();
    (rows.rows_read, rows.rows_written) = ((now.rows_read - before.rows_read) as i64, (now.rows_written - before.rows_written) as i64);
    if warnings > 0 {
        let mut room = 1 << 20;
        let shown = Box::pin(one(session, &Statement::new("SHOW WARNINGS"), &mut room)).await?;
        rows.warnings = shown.rows.into_iter().filter_map(warning).collect();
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
    let sql = sql.trim_start();
    let word: String = sql.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    sql.starts_with('(') || ["SELECT", "WITH", "TABLE", "VALUES", "SHOW"].iter().any(|w| word.eq_ignore_ascii_case(w))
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
mod tests {
    use super::*;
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
}
