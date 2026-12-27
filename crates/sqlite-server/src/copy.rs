//! The whole database, out and in: as a SQLite file or as SQL.

use crate::out::{Out, PIECE};
use crate::stream::both;
use crate::split::{self, Splitter};
use crate::{Config, Door, Refused, S};
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use sqlite_worker::{Bounds, Conn, Db, Error, Event, Hold, PAGE, Rewrite, Statement, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// Pages read at once, and pieces of about their size sent.
const PAGES: u32 = 64;
/// What the dump of a file holds at most: the pages it reads, those it sends, and those before them that are still on their way.
const DUMPING: usize = 5 * PAGES as usize * PAGE;
/// The most that a dump gathers before it begins: the schema, above all.
const PLAN: u64 = 32 << 20;
/// How long one table's rows may take to dump.
const TABLE: Duration = Duration::from_secs(600);
/// SQL is run in pieces of about this size.
const LOAD: usize = 1 << 20;
/// What an import of SQL holds at most: a statement, what came with its end, and a piece that is run.
const LOADING: usize = 12 << 20;
/// A file up to this size is looked at whole before it's imported. Of a larger one only the schema is: SQLite finds what is wrong
/// with the rest when it's read, as it would have where the file is from.
const CHECKED: usize = 256 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DumpFormat {
    #[default]
    Sqlite,
    Sql,
}

pub(crate) async fn dump_route(State(s): S, door: Door, Query(q): Query<DumpQuery>) -> Response {
    let run = async {
        let (caller, place) = s.admit(&door).await?;
        let db = caller.database.open().await?;
        dump_while(&db, q.format, &s.cfg, place).await
    };
    run.await.unwrap_or_else(|e| e.into_response())
}

#[derive(Deserialize)]
pub(crate) struct DumpQuery {
    #[serde(default)]
    format: DumpFormat,
}

pub(crate) async fn import_route(State(s): S, door: Door, body: Body) -> Response {
    let run = async {
        let (caller, _place) = s.admit(&door).await?;
        if caller.read_only {
            return Err(Refused::new(StatusCode::FORBIDDEN, "forbidden", "a read-only token can't import"));
        }
        let kind = door.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let db = caller.database.open().await?;
        import(&db, kind, body, &s.cfg).await
    };
    match run.await {
        Ok(size) => axum::Json(json!({ "size_bytes": size })).into_response(),
        Err(e) => e.into_response(),
    }
}

/// The database as it is now, streamed.
pub async fn dump(db: &Arc<Db>, format: DumpFormat) -> Result<Response, Refused> {
    dump_while(db, format, &Config::default(), ()).await
}

/// `kept` is, until the client has all of it, or doesn't read on, or it has taken too long.
async fn dump_while(db: &Arc<Db>, format: DumpFormat, cfg: &Config, kept: impl Send + 'static) -> Result<Response, Refused> {
    let (out, body) = Out::new(Instant::now() + cfg.copy_time, cfg.read_time);
    let headers = |kind| [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-store")];
    match format {
        DumpFormat::Sqlite => {
            let snapshot = db.store().snapshot().map_err(Error::from)?;
            let count = snapshot.pages();
            let held = (kept, db.memory().take(&db.who(), DUMPING.min(5 * count as usize * PAGE))?);
            let db = db.clone();
            tokio::spawn(async move {
                let _held = held;
                for from in (1..=count).step_by(PAGES as usize) {
                    let pages: Vec<u32> = (from..=count).take(PAGES as usize).collect();
                    match snapshot.read(&pages).await {
                        Ok(images) => {
                            db.read_pages(pages.len());
                            if !out.send(images.concat()).await {
                                return;
                            }
                        }
                        Err(e) => return out.fail(e),
                    }
                }
                out.finish().await;
            });
            Ok((headers("application/vnd.sqlite3"), [(header::CONTENT_LENGTH, (count as u64 * PAGE as u64).to_string())], body).into_response())
        }
        DumpFormat::Sql => {
            let mut c = db.connect().await?;
            // What can't be told in SQL is refused before the first byte.
            let plan = plan(&mut c).await?;
            c.rest();
            c.settle().await?;
            let db = db.clone();
            tokio::spawn(async move {
                let _kept = kept;
                let mut w = Writer { out, text: String::new(), held: None };
                match write_sql(&db, &mut c, plan, &mut w).await {
                    Ok(()) => w.out.finish().await,
                    Err(Some(e)) => w.out.fail(e),
                    Err(None) => {}
                }
            });
            Ok((headers("application/sql; charset=utf-8"), body).into_response())
        }
    }
}

/// For what is gathered, and for rows that are read one frame after the other.
const READ: Bounds = Bounds { read_only: true, time_ms: TABLE.as_millis() as u64, answer_bytes: PLAN, truncate: false };
const STREAM: Bounds = Bounds { answer_bytes: 1 << 40, ..READ };

async fn rows(c: &mut Conn, sql: &str) -> Result<Vec<Vec<Value>>, Error> {
    Ok(c.execute(Statement::new(sql, vec![]), READ).await?.rows)
}

fn name(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn string(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        _ => String::new(),
    }
}

/// What a dump holds, in its order.
struct Plan {
    version: i64,
    /// `CREATE` and the columns that are stored, `rowid` too for a virtual table.
    tables: Vec<(String, String, Vec<String>)>,
    sequences: bool,
    after: Vec<String>,
    /// What counts all of this.
    _held: Option<Hold>,
}

async fn plan(c: &mut Conn) -> Result<Plan, Refused> {
    c.execute(Statement::new("BEGIN", vec![]), READ).await?;
    let version = match rows(c, "PRAGMA user_version").await?.first().and_then(|r| r.first()) {
        Some(Value::Integer(n)) => *n,
        _ => 0,
    };
    let kinds: std::collections::HashMap<String, String> = rows(c, "SELECT name, type FROM pragma_table_list WHERE schema = 'main'").await?.iter().map(|r| (string(&r[0]), string(&r[1]))).collect();
    let mut plan = Plan { version, tables: vec![], sequences: false, after: vec![], _held: None };
    let schema = c.execute(Statement::new("SELECT type, name, sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type <> 'table', rowid", vec![]), READ).await?;
    plan._held = schema.hold;
    for r in schema.rows {
        let (kind, table, sql) = (string(&r[0]), string(&r[1]), string(&r[2]));
        if kind != "table" {
            plan.after.push(sql);
            continue;
        }
        if table == "sqlite_sequence" {
            plan.sequences = true;
        }
        let virt = kinds.get(&table).is_some_and(|k| k == "virtual");
        // (Statistics are gathered again, and a virtual table makes its own shadow tables.)
        if table.starts_with("sqlite_") || kinds.get(&table).is_some_and(|k| k == "shadow") {
            continue;
        }
        let flat: String = sql.to_lowercase().split_whitespace().collect();
        if virt && (flat.contains("content=''") || flat.contains("content=\"\"")) {
            return Err(Refused::new(StatusCode::BAD_REQUEST, "invalid", format!("the full-text index {table} keeps no text, so SQL can't tell what is in it: dump the database as a SQLite file (format=sqlite)")));
        }
        let info = c.execute(Statement::new("SELECT name FROM pragma_table_xinfo(?) WHERE hidden = 0", vec![Value::Text(table.clone())]), READ).await?.rows;
        let mut columns: Vec<String> = info.iter().map(|r| name(&string(&r[0]))).collect();
        if virt && !columns.iter().any(|c| c.eq_ignore_ascii_case("\"rowid\"") || c.eq_ignore_ascii_case("\"id\"")) {
            columns.insert(0, "rowid".into());
        }
        plan.tables.push((sql, name(&table), columns));
        c.rest();
    }
    Ok(plan)
}

/// The client is gone (`None`), or the database failed.
type Broken = Option<Error>;

struct Writer {
    out: Out,
    text: String,
    /// What counts `text`, as far as it's of rows.
    held: Option<Hold>,
}

impl Writer {
    async fn flush(&mut self, at: usize) -> Result<(), Broken> {
        if self.text.len() <= at {
            return Ok(());
        }
        let _held = self.held.take();
        if self.out.send(std::mem::take(&mut self.text)).await { Ok(()) } else { Err(None) }
    }
}

async fn write_sql(db: &Db, c: &mut Conn, plan: Plan, w: &mut Writer) -> Result<(), Broken> {
    w.text.push_str("PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\n");
    if plan.version != 0 {
        w.text.push_str(&format!("PRAGMA user_version={};\n", plan.version));
    }
    for (create, table, columns) in plan.tables {
        w.text.push_str(&format!("{create};\n"));
        if !columns.is_empty() {
            write_rows(db, c, &table, &columns, w).await?;
        }
    }
    if plan.sequences {
        w.text.push_str("DELETE FROM sqlite_sequence;\n");
        write_rows(db, c, "sqlite_sequence", &["name".into(), "seq".into()], w).await?;
    }
    for sql in plan.after {
        w.text.push_str(&format!("{sql};\n"));
    }
    w.text.push_str("COMMIT;\n");
    w.flush(0).await
}

async fn write_rows(db: &Db, c: &mut Conn, table: &str, columns: &[String], w: &mut Writer) -> Result<(), Broken> {
    let columns = columns.join(",");
    c.start(Statement::new(format!("SELECT {columns} FROM {table}"), vec![]), STREAM).await.map_err(Some)?;
    loop {
        match c.next().await.map_err(Some)? {
            Event::Columns(..) => {}
            Event::Rows(rows, _held) => {
                for row in rows {
                    // (As SQL a value is up to twice as long.)
                    let length = row.iter().map(|v| 32 + 2 * v.bytes()).sum::<usize>() + table.len() + columns.len();
                    w.held = both(w.held.take(), Some(db.memory().take(&db.who(), length).map_err(|e| Some(e.into()))?));
                    w.text.push_str(&format!("INSERT INTO {table}({columns}) VALUES("));
                    for (i, v) in row.iter().enumerate() {
                        if i > 0 {
                            w.text.push(',');
                        }
                        literal(&mut w.text, v);
                    }
                    w.text.push_str(");\n");
                    w.flush(PIECE).await?;
                }
                c.rest();
            }
            Event::End(r) => {
                c.rest();
                return r.map(|_| ()).map_err(|e| Some(e.into()));
            }
        }
    }
}

/// A value as SQL that means exactly it.
fn literal(out: &mut String, v: &Value) {
    use std::fmt::Write;
    let hex = |out: &mut String, b: &[u8]| {
        for b in b {
            let _ = write!(out, "{b:02x}");
        }
    };
    match v {
        Value::Null => out.push_str("NULL"),
        // (The smallest integer can't be written as one: its digits alone are too large.)
        Value::Integer(i64::MIN) => out.push_str("(-9223372036854775807-1)"),
        Value::Integer(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Real(n) if n.is_infinite() => out.push_str(if *n > 0.0 { "9e999" } else { "-9e999" }),
        Value::Real(n) => {
            let _ = write!(out, "{n:?}");
        }
        Value::Text(s) if s.contains('\0') => {
            out.push_str("CAST(x'");
            hex(out, s.as_bytes());
            out.push_str("' AS TEXT)");
        }
        Value::Text(s) => {
            let _ = write!(out, "'{}'", s.replace('\'', "''"));
        }
        Value::Blob(b) => {
            out.push_str("x'");
            hex(out, b);
            out.push('\'');
        }
    }
}

/// Fill the database from a SQLite file (`application/vnd.sqlite3`) or from SQL (`application/sql`): all of it or nothing. The
/// database's size after it.
pub async fn import(db: &Arc<Db>, content_type: &str, body: Body, cfg: &Config) -> Result<u64, Refused> {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    // One end for all of it, which nothing that the client does moves. (What is given up then has changed nothing.)
    let late = |time: Duration| Refused::late(&format!("the import took longer than {} s, and nothing was imported. A SQLite file is imported faster than SQL", time.as_secs()));
    let pages = match kind {
        "application/vnd.sqlite3" | "application/x-sqlite3" | "application/octet-stream" => {
            let (to, count) = tokio::time::timeout(cfg.copy_time, read_file(db, body)).await.map_err(|_| late(cfg.copy_time))??;
            to.finish(count).await.map_err(unsure)?;
            count
        }
        "application/sql" | "text/plain" | "text/sql" => {
            let before = db.store().snapshot().map_err(Error::from)?.pages();
            let mut c = db.connect().await?;
            let mut done = tokio::time::timeout(cfg.load_time, load_sql(db, &mut c, body, cfg)).await.unwrap_or_else(|_| Err(late(cfg.load_time)));
            if c.committed().is_some() {
                return Err(Refused::uncertain("the SQL ended its transaction by itself, and a part of it may be kept: look at the database"));
            }
            if done.is_ok() {
                // (Beyond that end: from here on it may be kept, whatever the clock says.)
                done = match c.sequence("COMMIT".into(), Bounds { read_only: false, time_ms: cfg.statement_time.as_millis() as u64, answer_bytes: 0, truncate: false }).await {
                    Ok(_) => Ok(()),
                    Err(e @ Error::Sql(_)) => Err(e.into()),
                    Err(e) => return Err(unsure(e)),
                };
            }
            // (Also before an error: it may tell of a row that another connection wrote just now.)
            c.settle().await.map_err(|e| if done.is_ok() { unsure(e) } else { e.into() })?;
            done?;
            c.committed().unwrap_or(before)
        }
        _ => return Err(Refused::invalid("Content-Type says what it is: application/vnd.sqlite3 for a SQLite file, application/sql for SQL")),
    };
    // (From the commit itself: the database may be another node's by now, and that is no reason to import it again.)
    Ok(pages as u64 * PAGE as u64)
}

/// An import whose end nobody has heard of.
fn unsure(e: Error) -> Refused {
    tracing::warn!(error = %e, "an import's commit wasn't answered");
    Refused::uncertain("whether the import was kept isn't known: look at the database before you import it again")
}

async fn piece(body: &mut axum::body::BodyDataStream) -> Result<Option<Bytes>, Refused> {
    body.next().await.transpose().map_err(|_| Refused::invalid("the body didn't arrive whole: nothing was imported"))
}

/// A SQLite file as it will be the database, and its size in pages.
async fn read_file(db: &Arc<Db>, body: Body) -> Result<(Rewrite, u32), Refused> {
    let not_empty = || Refused::new(StatusCode::CONFLICT, "not_empty", "the database has tables already: import a SQLite file into a new one");
    let version = {
        let mut c = db.connect().await?;
        let empty = rows(&mut c, "SELECT 1 FROM sqlite_schema LIMIT 1").await?.is_empty();
        c.settle().await?;
        if !empty {
            return Err(not_empty());
        }
        c.state().version
    };
    let mut to = db.rewrite().await?;
    if to.version() != version {
        return Err(not_empty());
    }
    let mut body = body.into_data_stream();
    let (mut have, mut first, mut count) = (bytes::BytesMut::new(), None, 0u32);
    loop {
        let piece = piece(&mut body).await?;
        let over = piece.is_none();
        have.extend_from_slice(&piece.unwrap_or_default());
        let whole = have.len() / PAGE;
        if whole >= PAGES as usize || over {
            let mut pages = vec![];
            for _ in 0..whole {
                let page = have.split_to(PAGE).freeze();
                count = count.checked_add(1).filter(|n| *n <= db.limits().max_pages).ok_or_else(|| Refused::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the file is larger than a database may be"))?;
                if count == 1 {
                    // (Its header is made whole once the file's length is known.)
                    check_header(&page)?;
                    first = Some(page);
                } else {
                    pages.push((count, page));
                }
            }
            to.put(pages).await?;
        }
        if over {
            break;
        }
    }
    let Some(first) = first.filter(|_| have.is_empty()) else { return Err(Refused::invalid("the body isn't a SQLite file, or not a whole one")) };
    let (first, count) = own_header(&first, count);
    to.put(vec![(1, first)]).await?;
    // SQLite looks at it, in its confined process, before it's the database: one that is broken never is.
    let small = count as usize * PAGE <= CHECKED;
    let damaged = |what: &str| Refused::invalid(format!("the SQLite file is damaged, and wasn't imported: {what}"));
    match to.ask(count, if small { "PRAGMA quick_check(1)" } else { "SELECT count(*) FROM sqlite_schema" }, READ).await {
        Ok(a) if !small || a.rows.first().is_some_and(|r| r[0] == Value::Text("ok".into())) => {}
        Ok(a) => return Err(damaged(&a.rows.first().map(|r| string(&r[0])).unwrap_or_default())),
        Err(Error::Sql(e)) => return Err(damaged(&e.message)),
        Err(e) => return Err(e.into()),
    }
    Ok((to, count))
}

fn check_header(page: &[u8]) -> Result<(), Refused> {
    if !page.starts_with(b"SQLite format 3\0") {
        return Err(Refused::invalid("the body isn't a SQLite file"));
    }
    let size = match u16::from_be_bytes([page[16], page[17]]) {
        1 => 65536,
        n => n as usize,
    };
    if size != PAGE {
        return Err(Refused::invalid(format!("the file's pages have {size} bytes, not {PAGE}: run PRAGMA journal_mode = DELETE; PRAGMA page_size = {PAGE}; VACUUM; on it first, or import it as SQL")));
    }
    Ok(())
}

/// A file's first page as this database's: not in WAL mode, and with its size, which is the smaller of what it says and what came.
fn own_header(page: &[u8], came: u32) -> (Bytes, u32) {
    let mut p = page.to_vec();
    let at = |p: &[u8], i: usize| u32::from_be_bytes(p[i..i + 4].try_into().unwrap());
    let says = at(&p, 28);
    let count = if at(&p, 24) == at(&p, 92) && (1..=came).contains(&says) { says } else { came };
    (p[18], p[19]) = (1, 1);
    p[28..32].copy_from_slice(&count.to_be_bytes());
    p.copy_within(24..28, 92);
    (p.into(), count)
}

/// Run all of an import's SQL in a transaction, which is still open then.
async fn load_sql(db: &Arc<Db>, c: &mut Conn, body: Body, cfg: &Config) -> Result<(), Refused> {
    let until = Instant::now() + cfg.load_time;
    let bounds = || Bounds { read_only: false, time_ms: cfg.statement_time.min(until.saturating_duration_since(Instant::now())).as_millis() as u64, answer_bytes: 0, truncate: false };
    let _held = db.memory().take(&db.who(), LOADING)?;
    // (As SQLite's own shell loads a dump: its tables come in any order.)
    c.sequence("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE;".into(), bounds()).await?;
    let mut body = body.into_data_stream();
    let (mut bytes, mut text, mut ready) = (vec![], Splitter::new(), String::new());
    loop {
        let piece = piece(&mut body).await?;
        let over = piece.is_none();
        bytes.extend_from_slice(&piece.unwrap_or_default());
        // A character may be cut in two between pieces.
        let whole = match std::str::from_utf8(&bytes) {
            Ok(s) => s.len(),
            Err(e) if e.error_len().is_none() && !over => e.valid_up_to(),
            Err(_) => return Err(Refused::invalid("the SQL isn't valid UTF-8: nothing was imported")),
        };
        text.push(std::str::from_utf8(&bytes[..whole]).expect("just checked"));
        bytes.drain(..whole);
        if over && !split::blank(text.rest()) {
            // The last statement needs no semicolon.
            text.push("\n;");
        }
        while let Some(p) = text.next() {
            match p.word.as_str() {
                // It is one transaction, whatever the dump says of it.
                "BEGIN" | "COMMIT" | "END" | "" => {}
                "ROLLBACK" => return Err(Refused::invalid("the SQL says ROLLBACK: nothing was imported")),
                _ => ready.push_str(&p.sql),
            }
            if ready.len() >= LOAD {
                c.sequence(std::mem::take(&mut ready), bounds()).await?;
            }
        }
        if text.rest().len() as u64 > db.limits().sql_bytes {
            return Err(Refused::too_large("a statement of the SQL", db.limits().sql_bytes as usize));
        }
        if over {
            break;
        }
    }
    c.sequence(ready, bounds()).await?;
    Ok(())
}
