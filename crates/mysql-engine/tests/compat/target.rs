//! What a script is played against, and an answer as the text that records hold.

use mysql_async::consts::ColumnType;
use mysql_async::prelude::{Protocol, Queryable};
use mysql_async::{Conn, Error, Opts, OptsBuilder, QueryResult, Value};
use std::fmt::Write;

/// One answer: `text` is what an application sees, `meta` the columns' definitions on the wire.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub meta: String,
}

pub struct Session(Conn);

pub async fn connect(url: &str, database: &str) -> Result<Session, Error> {
    let mut conn = Conn::new(options(url)?.db_name(Some(database))).await?;
    // As the mysql client and most drivers of 8.x: utf8mb4 with its default collation. (Of an engine
    // that can't do this yet the script says so.)
    let _ = conn.query_drop("SET NAMES utf8mb4").await;
    // NOW() is this moment in the whole session, so that records stay true.
    let _ = conn.query_drop("SET timestamp = 1767225600.5").await;
    Ok(Session(conn))
}

/// With the limits given the driver asks the server nothing by itself.
fn options(url: &str) -> Result<OptsBuilder, Error> {
    let opts = OptsBuilder::from_opts(Opts::from_url(url)?);
    Ok(opts.prefer_socket(false).max_allowed_packet(Some(64 << 20)).wait_timeout(Some(28_800)))
}

#[allow(dead_code)] // tests/random.rs
pub async fn execute(url: &str, sql: &str) -> Result<(), Error> {
    let mut c = Conn::new(options(url)?).await?;
    c.query_drop(sql).await?;
    c.disconnect().await
}

/// The server as a new one: only its own databases and users.
pub async fn reset(url: &str) -> Result<(), Error> {
    let mut c = Conn::new(options(url)?).await?;
    let own = "'mysql','sys','information_schema','performance_schema'";
    let databases: Vec<String> =
        c.query(format!("SELECT schema_name FROM information_schema.schemata WHERE schema_name NOT IN ({own})")).await?;
    c.query_drop("SET foreign_key_checks = 0").await?;
    for d in databases {
        c.query_drop(format!("DROP DATABASE `{}`", d.replace('`', "``"))).await?;
    }
    let users: Vec<(String, String)> =
        c.query("SELECT user, host FROM mysql.user WHERE user NOT IN ('root', 'roll') AND user NOT LIKE 'mysql.%'").await?;
    for (user, host) in users {
        c.query_drop(format!("DROP USER '{user}'@'{host}'")).await?;
    }
    c.query_drop("CREATE DATABASE test").await?;
    c.disconnect().await
}

impl Session {
    pub async fn leave(self) {
        let _ = self.0.disconnect().await;
        // The server rolls back what was open a moment after the connection is gone.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    pub async fn run(&mut self, sql: &str, volatile: &[String], ordered: bool, unasked: bool) -> Reply {
        let mut reply = Reply::default();
        let warnings = match self.answer(sql, volatile, ordered, &mut reply).await {
            Ok(n) => n,
            Err(Error::Server(e)) => {
                let _ = writeln!(reply.text, "  error {} {} {}", e.code, e.state, escape(e.message.as_bytes()));
                0
            }
            Err(e) => {
                let _ = writeln!(reply.text, "  connection lost: {e}");
                0
            }
        };
        if unasked {
            let _ = writeln!(reply.text, "  warnings {warnings}");
        } else if warnings > 0 && !sql.to_ascii_lowercase().starts_with("show warnings") {
            match self.0.query::<(String, u16, String), _>("SHOW WARNINGS").await {
                Ok(all) => {
                    for (level, code, message) in all {
                        let _ = writeln!(reply.text, "  {} {code} {}", level.to_lowercase(), escape(message.as_bytes()));
                    }
                }
                Err(e) => {
                    let _ = writeln!(reply.text, "  {warnings} warnings, and SHOW WARNINGS failed: {e}");
                }
            }
        }
        reply
    }

    #[allow(dead_code)] // tests/random.rs
    /// Without warnings: how many there are depends on the plan.
    pub async fn quiet(&mut self, sql: &str, ordered: bool) -> String {
        let mut reply = Reply::default();
        match self.answer(sql, &[], ordered, &mut reply).await {
            Ok(_) => reply.text,
            Err(Error::Server(e)) => format!("  error {} {} {}", e.code, e.state, escape(e.message.as_bytes())),
            Err(e) => panic!("connection lost: {e}: {sql}"),
        }
    }

    /// Prepared and run with these parameters. `Err`: it can't be prepared, and what the server said.
    #[allow(dead_code)] // tests/compat.rs
    pub async fn execute(&mut self, sql: &str, values: Vec<Value>, volatile: &[String], ordered: bool) -> Result<Reply, String> {
        let statement = self.0.prep(sql).await.map_err(|e| if let Error::Server(e) = &e { e.code.to_string() } else { e.to_string() })?;
        let mut reply = Reply::default();
        let read = match self.0.exec_iter(&statement, values).await {
            Ok(result) => read(result, volatile, ordered, &mut reply).await.map(|_| ()),
            Err(e) => Err(e),
        };
        match read {
            Ok(()) => {}
            Err(Error::Server(e)) => _ = writeln!(reply.text, "  error {} {} {}", e.code, e.state, escape(e.message.as_bytes())),
            Err(e) => _ = writeln!(reply.text, "  connection lost: {e}"),
        }
        let _ = self.0.close(statement).await;
        Ok(reply)
    }

    async fn answer(&mut self, sql: &str, volatile: &[String], ordered: bool, out: &mut Reply) -> Result<u16, Error> {
        read(self.0.query_iter(sql).await?, volatile, ordered, out).await
    }
}

async fn read<P: Protocol>(mut result: QueryResult<'_, 'static, P>, volatile: &[String], ordered: bool, out: &mut Reply) -> Result<u16, Error> {
    while let Some(columns) = result.columns() {
        if columns.is_empty() {
            let _ = write!(out.text, "  ok {}", result.affected_rows());
            if let Some(id) = result.last_insert_id() {
                let _ = write!(out.text, " id {id}");
            }
            let info = result.info();
            let _ = writeln!(out.text, "{}{}", if info.is_empty() { "" } else { " " }, info);
            if result.is_empty() {
                break;
            }
            result.next().await?;
            continue;
        }
        let names: Vec<_> = columns.iter().map(|c| escape(c.name_ref())).collect();
        let _ = writeln!(out.text, "  = {}", names.join(" | "));
        for c in columns.iter() {
            let _ = writeln!(out.meta, "# {}", describe(c));
        }
        let mut rows = Vec::new();
        while let Some(row) = result.next().await? {
            let cells = columns.iter().zip(row.unwrap()).map(|(c, v)| {
                if volatile.contains(&c.name_str().to_lowercase()) { "*".into() } else { cell(c, v) }
            });
            rows.push(cells.collect::<Vec<String>>().join(" | "));
        }
        if !ordered {
            rows.sort();
        }
        for r in &rows {
            let _ = writeln!(out.text, "  {r}");
        }
        let _ = writeln!(out.text, "  rows {}", rows.len());
    }
    Ok(result.warnings())
}

fn cell(c: &mysql_async::Column, v: Value) -> String {
    match v {
        Value::NULL => "\\N".into(),
        Value::Bytes(b)
            if c.character_set() == 63 && c.column_type() != ColumnType::MYSQL_TYPE_JSON && !printable(&b) =>
        {
            b.iter().fold("0x".to_string(), |s, b| format!("{s}{b:02x}"))
        }
        Value::Bytes(b) => escape(&b),
        other => other.as_sql(false),
    }
}

fn printable(b: &[u8]) -> bool {
    b.iter().all(|b| (0x20..0x7f).contains(b))
}

pub fn escape(b: &[u8]) -> String {
    let mut out = String::new();
    for chunk in b.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '|' => out.push_str("\\|"),
                c if c.is_control() => _ = write!(out, "\\u{{{:x}}}", c as u32),
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out
}

fn describe(c: &mysql_async::Column) -> String {
    let kind = format!("{:?}", c.column_type()).replace("MYSQL_TYPE_", "").to_lowercase();
    let mut s = format!("{} {kind}({}", escape(c.name_ref()), c.column_length());
    if c.decimals() > 0 {
        let _ = write!(s, ",{}", c.decimals());
    }
    s.push(')');
    if !matches!(c.column_type(), ColumnType::MYSQL_TYPE_NULL) {
        let _ = write!(s, " charset {}", c.character_set());
    }
    // (Which names and key flags the server gives its own views' columns changes with its caches.)
    let own = c.schema_ref().is_empty() || c.schema_str().eq_ignore_ascii_case("information_schema");
    for (name, _) in c.flags().iter_names().filter(|(name, _)| !(own && name.ends_with("_KEY_FLAG"))) {
        let _ = write!(s, " {}", name.trim_end_matches("_FLAG").to_lowercase());
    }
    if own {
        return s;
    }
    if !c.org_table_ref().is_empty() || !c.table_ref().is_empty() {
        let _ = write!(s, " from {}.{}", c.schema_str(), c.table_str());
        if c.org_table_ref() != c.table_ref() || c.org_name_ref() != c.name_ref() {
            let _ = write!(s, " ({}.{})", c.org_table_str(), c.org_name_str());
        }
    }
    s
}
