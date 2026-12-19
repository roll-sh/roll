//! A template database's rows without a client (docs/apps/README.md, "Data tab"; Railway's Data
//! tab, Heroku's Dataclips): `GET …/template/tables` lists a MySQL's tables, a MongoDB's
//! collections or a RabbitMQ's queues, `GET …/template/tables/{table}/columns` one's columns (the
//! editor's completion), and `POST …/template/query` runs one read in the
//! environment's live instance, as its backups' dumps run there ([`crate::template`]).
//!
//! Every read signs in as [`READER`], an account that can only read ([`Template::reader`]: MySQL's
//! `SELECT, SHOW VIEW`, MongoDB's `readAnyDatabase`), never as root: what keeps the data tab
//! read-only is the server's own grants, and the checks here are layers before them (review 25,
//! finding 1: the `mysql` client and MySQL's lexer disagreed on a comment). An environment
//! without it yet is a 409, never root.
//!
//! Nothing goes on a command line: the reader's password and the query are in the exec's
//! environment (a 0600 env file, [`crate::runtime::Runtime::exec_output_env`]), the query on
//! one line, reaching the client on its stdin (MySQL's, through the shell's own `printf`) or
//! in its script's environment (mongosh's). Reads only: MySQL takes one statement that reads, in a session that is
//! `READ ONLY`; MongoDB a `find` or an `aggregate` with no `$out` or `$merge`; neither takes a
//! control character. Both end in the server at [`TIMEOUT`] too (`max_execution_time`,
//! `maxTimeMS`), not only by the client's kill. An answer holds
//! at most [`MAX_ROWS`] rows and [`MAX_BYTES`] of the client's output, and says what was cut; the
//! output is cut in the instance (`head -c`), so a big table stops streaming there, and parsed
//! only as far as it goes.

use crate::data_source::Source;
use crate::integrations::Acting;
use crate::template::{READER, Template};
use crate::template_saved::SavedQuery;
use crate::{Apps, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The most rows an answer holds (a request's `limit`, default [`DEFAULT_ROWS`]).
pub const MAX_ROWS: usize = 500;
pub const DEFAULT_ROWS: usize = 100;
/// The most of the client's output read: the rows up to it are the answer.
pub const MAX_BYTES: usize = 1 << 20;
/// A query is stopped after this: by the server (MySQL's `max_execution_time`, MongoDB's
/// `maxTimeMS`, in [`MYSQL`] and [`MONGO_QUERY`]), and its client killed in the instance.
pub const TIMEOUT: Duration = Duration::from_secs(15);
const _: () = assert!(TIMEOUT.as_secs() == 15, "MYSQL's and MONGO_QUERY's 15000 ms");
/// The longest query taken (escaped, it stays under Linux's 128 KiB for one variable).
pub const MAX_QUERY: usize = 16 << 10;
/// The most tables (collections, queues) listed.
pub const MAX_TABLES: usize = 1000;
/// The most columns (fields) a table's read answers.
pub const MAX_COLUMNS: usize = 1000;
/// The documents a collection's fields are read from: its first ones.
pub const FIELD_SAMPLE: usize = 100;
const _: () = assert!(FIELD_SAMPLE == 100, "MONGO_FIELDS' limit(100)");
/// The longest table or database name taken (MySQL's are 64 characters, MongoDB's namespace 255 bytes).
pub(crate) const MAX_NAME: usize = 256;

/// A table's, database's or schema's name as the columns' read takes it: 1–[`MAX_NAME`] bytes, no
/// control character.
pub(crate) fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= MAX_NAME && !n.chars().any(|c| c.is_control())
}

/// `POST …/template/query`'s body: a query, a saved one's id ([`crate::template_saved`]) or a
/// table to browse ([`crate::template_browse`]), on `source` (the template database by default,
/// or `pg:<ref>`: [`crate::data_source`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryAsk {
    pub query: Option<String>,
    pub saved: Option<String>,
    pub browse: Option<crate::template_browse::Browse>,
    pub source: Option<String>,
    pub limit: Option<usize>,
    /// A download: the answer as a CSV or JSON file (api.rs), streamed up to
    /// [`crate::template_stream::STREAM_ROWS`] rows (all of them by default) and
    /// [`crate::template_stream::STREAM_BYTES`].
    pub format: Option<Format>,
}

/// What a download is.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Csv,
    Json,
}

/// What a query answered: its columns (MongoDB's: every top-level field its documents have, in
/// the order they first come) and rows, each value a string or null (MySQL's) or a JSON value
/// in relaxed Extended JSON (MongoDB's; a field a document hasn't is null).
#[derive(Serialize, Debug)]
pub struct Answer {
    pub template: &'static str,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// What was left out: `rows` (there were more than `limit`), `bytes` (the output passed
    /// [`MAX_BYTES`], or a download's [`crate::template_stream::STREAM_BYTES`]: the rows before
    /// it), `stopped` (a streamed download's run ended before its rows did: past [`TIMEOUT`], or
    /// failed), or none.
    pub cut: Option<Cut>,
    pub limit: usize,
    pub took_ms: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    Rows,
    Bytes,
    Stopped,
}

/// `GET …/template/tables`.
#[derive(Serialize, Debug)]
pub struct Tables {
    pub template: &'static str,
    pub tables: Vec<Table>,
    /// More than [`MAX_TABLES`]: the first ones.
    pub cut: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Table {
    /// MySQL's schema, MongoDB's database, a linked Postgres' schema (RabbitMQ's queues: the vhost).
    pub database: String,
    pub name: String,
    /// `table`, `view` (MySQL, MongoDB, Postgres), `collection` (MongoDB), `materialized_view` or
    /// `foreign_table` (Postgres) or `queue` (RabbitMQ).
    pub kind: String,
    /// Its rows (an estimate: MySQL's `table_rows`, MongoDB's `estimatedDocumentCount`, Postgres'
    /// `reltuples`), or a queue's messages; none for a view.
    pub rows: Option<u64>,
}

/// `GET …/template/tables/{table}/columns`: a table's columns, in their order (MySQL's), or the
/// fields a collection's first [`FIELD_SAMPLE`] documents have, in the order they first come
/// (MongoDB's). The Data tab's editor completes them, and its table browser shows and filters by
/// each one's type and links its foreign keys (`fields`).
#[derive(Serialize, Debug)]
pub struct Columns {
    pub template: &'static str,
    /// `fields`' names, for clients from before them.
    pub columns: Vec<String>,
    pub fields: Vec<Field>,
    /// More than [`MAX_COLUMNS`]: the first ones.
    pub cut: bool,
    /// What a browse's pages end their order with, so none repeats or skips a row (review 33,
    /// finding 7): the primary key's columns, or with none (a view too) every column. Read with
    /// the columns, never from a request; a MongoDB collection's is `_id`, always.
    #[serde(skip)]
    pub key: Vec<String>,
    /// `key` is a primary key (or `_id`): unique, and ordered as its type orders.
    #[serde(skip)]
    pub key_unique: bool,
    /// Its binary columns (MySQL's `BINARY`, `VARBINARY` and `BLOB`s, shown as `0x…`).
    #[serde(skip)]
    pub binary: Vec<String>,
}

/// One column as the table's catalog says it is (Supabase's table editor shows the same): its
/// type as the database writes it (MySQL's `column_type`, Postgres' `format_type`, the BSON types
/// a collection's sampled documents hold there, `|` between), whether it may be null (a field
/// some sampled document lacks may), whether it's in the primary key (MongoDB's `_id`), and the
/// column a foreign key on it references (one of a composite key's: its own).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub nullable: bool,
    pub primary_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Reference>,
}

/// What a foreign key references: a MySQL's `database` or a Postgres' `schema`, its table and
/// column.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub table: String,
    pub column: String,
}

/// A table's columns from its read, at most [`MAX_COLUMNS`], and its browse's tiebreak
/// ([`Columns::key`]): `fixed` (MongoDB's `_id`, its primary key then), else the primary key's
/// columns, else every column.
pub(crate) fn columns_and_key(template: &'static str, mut fields: Vec<Field>, cut: bool, fixed: Option<&str>, binary: Vec<String>) -> Columns {
    fields.truncate(MAX_COLUMNS);
    if let Some(k) = fixed {
        for f in fields.iter_mut().filter(|f| f.name == k) {
            (f.primary_key, f.nullable) = (true, false);
        }
    }
    let names = |pk: bool| fields.iter().filter(|f| !pk || f.primary_key).map(|f| f.name.clone()).collect::<Vec<_>>();
    let (key, key_unique) = match fixed {
        Some(k) => (vec![k.to_string()], true),
        None if fields.iter().any(|f| f.primary_key) => (names(true), true),
        None => (names(false), false),
    };
    Columns { template, columns: names(false), fields, cut, key, key_unique, binary }
}

/// A row of [`Apps::template_columns`]' MySQL read (`name`, `pk`, `bin`, `type`, `nullable`,
/// `rdb`, `rtable`, `rcol`) as a column, and whether it's binary.
fn mysql_field(r: &[Value]) -> Option<(Field, bool)> {
    let s = |i: usize| r.get(i).and_then(Value::as_str).map(str::to_string);
    let references = match (s(6), s(7)) {
        (Some(table), Some(column)) => Some(Reference { database: s(5), schema: None, table, column }),
        _ => None,
    };
    let field = Field { name: s(0)?, ty: s(3).unwrap_or_default(), nullable: s(4).as_deref() != Some("0"), primary_key: s(1).as_deref() == Some("1"), references };
    Some((field, s(2).as_deref() == Some("1")))
}

/// A line of the MongoDB fields' read (`[name, types, missing somewhere]`) as a column: its types
/// but null, `|` between (`null` when that's all it held), nullable when it held null or a sampled
/// document lacked it.
fn mongo_field((name, types, missing): (String, Vec<String>, bool)) -> Field {
    let held: Vec<&str> = types.iter().map(String::as_str).filter(|t| *t != "null").collect();
    let ty = if held.is_empty() { "null".to_string() } else { held.join("|") };
    Field { name, ty, nullable: missing || held.len() < types.len(), primary_key: false, references: None }
}

/// mysql as [`READER`] (its password from the exec's environment), reading its statement from
/// stdin (`--binary-mode`: none of the client's own commands but `delimiter`, which
/// [`mysql_statement`] refuses), in a session that only reads and whose statements end at
/// [`TIMEOUT`] in the server (set again on a reconnect, which is off anyway). XML keeps a NULL
/// apart from the string `NULL`. Its character set is utf8mb4 whatever the image's locale (none:
/// latin1 then, every non-ASCII value, name and table mangled; review 33, finding 6). Its
/// `information_schema` numbers are the server's now (`information_schema_stats_expiry = 0`):
/// MySQL otherwise keeps a table's `table_rows` for a day, so a table grown from 1 row to 4,096
/// still read 1 (review 34, finding 3).
pub(crate) const MYSQL: &str = concat!(
    "r() { MYSQL_PWD=\"$ROLL_READ_PASSWORD\" mysql -uroll_read --default-character-set=utf8mb4 --xml --quick --binary-mode --binary-as-hex --skip-reconnect ",
    "--init-command='SET SESSION transaction_read_only = ON, max_execution_time = 15000, information_schema_stats_expiry = 0' ${MYSQL_DATABASE:+-D\"$MYSQL_DATABASE\"}; }; ",
    "{ printf '%b' \"$ROLL_QUERY\" | r; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"",
);

/// mongosh as [`READER`], signed in from its script (its password from the exec's environment),
/// the query decoded there, ended by the server at [`TIMEOUT`]; one relaxed Extended JSON document
/// a line.
pub(crate) const MONGO_QUERY: &str = "{ mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(\"roll_read\", e.ROLL_READ_PASSWORD);
const q = EJSON.parse(e.ROLL_QUERY);
const n = Number(e.ROLL_LIMIT) + 1;
const d = db.getSiblingDB(q.database || e.MONGO_INITDB_DATABASE || \"app\");
let c;
if (q.find !== undefined) {
  c = d.getCollection(q.find).find(q.filter || {}, q.projection || {}).maxTimeMS(15000);
  if (q.sort) c = c.sort(Array.isArray(q.sort) ? new Map(q.sort) : q.sort);
  if (q.skip) c = c.skip(q.skip);
  c = c.limit(Math.min(q.limit || n, n));
} else {
  c = d.getCollection(q.aggregate).aggregate([...q.pipeline, { $limit: n }], { maxTimeMS: 15000 });
}
while (c.hasNext()) print(EJSON.stringify(c.next(), { relaxed: true }));
'; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"";

/// Every database's collections but MongoDB's own (`admin`, `config`, `local`, `system.*`), as
/// [`READER`].
const MONGO_TABLES: &str = "{ mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(\"roll_read\", e.ROLL_READ_PASSWORD);
let k = 0;
all: for (const x of db.adminCommand({ listDatabases: 1, nameOnly: true }).databases) {
  if ([\"admin\", \"config\", \"local\"].includes(x.name)) continue;
  const d = db.getSiblingDB(x.name);
  for (const c of d.getCollectionInfos({}, true, true)) {
    if (c.name.startsWith(\"system.\")) continue;
    if (k++ > Number(e.ROLL_LIMIT)) break all;
    let rows = null;
    if (c.type === \"collection\") { try { rows = d.getCollection(c.name).estimatedDocumentCount(); } catch (x) {} }
    print(EJSON.stringify({ database: x.name, name: c.name, kind: c.type, rows: rows }, { relaxed: true }));
  }
}
'; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"";

/// The top-level fields of a collection's first [`FIELD_SAMPLE`] documents (`ROLL_QUERY` is
/// `{collection, database?}`), as [`READER`], one a line as JSON `[name, BSON types seen, missing
/// from a sampled document]`, at most `ROLL_LIMIT` + 1. The server sends each document's keys and
/// their values' types only (`$objectToArray`, `$type`), never the documents.
const MONGO_FIELDS: &str = "{ mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(\"roll_read\", e.ROLL_READ_PASSWORD);
const q = JSON.parse(e.ROLL_QUERY);
const d = db.getSiblingDB(q.database || e.MONGO_INITDB_DATABASE || \"app\");
const c = d.getCollection(q.collection).aggregate([{ $limit: 100 }, { $project: { _id: 0, k: { $map: { input: { $objectToArray: \"$$ROOT\" }, in: [\"$$this.k\", { $type: \"$$this.v\" }] } } } }], { maxTimeMS: 15000 });
const seen = new Map();
let docs = 0;
while (c.hasNext() && seen.size <= Number(e.ROLL_LIMIT)) {
  docs++;
  for (const [k, t] of c.next().k) {
    const f = seen.get(k) || { t: new Set(), n: 0 };
    f.t.add(t);
    f.n++;
    seen.set(k, f);
  }
}
for (const [k, f] of [...seen].slice(0, Number(e.ROLL_LIMIT) + 1)) print(JSON.stringify([k, [...f.t], f.n < docs]));
'; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"";

/// The vhost on its first line, then its queues and their messages, a tab between.
const RABBITMQ_TABLES: &str = "v=${RABBITMQ_DEFAULT_VHOST:-/}; { printf '%s\\n' \"$v\"; rabbitmqctl --quiet --no-table-headers list_queues -p \"$v\" name messages; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"";

const MYSQL_TABLES: &str = "SELECT table_schema AS `database`, table_name AS `name`, table_type AS `kind`, table_rows AS `rows` FROM information_schema.tables WHERE table_schema NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys') ORDER BY 1, 2 LIMIT 1001";

/// What the client printed, and how it ended.
struct Ran {
    out: Vec<u8>,
    /// More than [`MAX_BYTES`] came: `out` is cut there.
    over: bool,
}

impl Apps {
    /// `GET …/template/tables`.
    pub async fn template_tables(self: &Arc<Self>, service: &str, env: &str) -> Result<Tables> {
        let t = self.template_of(service).await?;
        let reader = self.reader(service, env, t).await?;
        let target = self.data_target(service, env).await?;
        let (command, query) = match t {
            Template::Mysql => (MYSQL, one_line(MYSQL_TABLES)),
            Template::Mongodb => (MONGO_TABLES, String::new()),
            Template::Rabbitmq => (RABBITMQ_TABLES, String::new()),
        };
        let ran = self.run_data(&target.instance, command, &query, MAX_TABLES, &reader).await?;
        let mut tables = match t {
            Template::Mysql => {
                let (cols, rows, _) = mysql_xml(&ran.out, MAX_TABLES + 1);
                let at = |name: &str| cols.iter().position(|c| c == name);
                let (d, n, k, r) = (at("database"), at("name"), at("kind"), at("rows"));
                let s = |row: &[Value], i: Option<usize>| i.and_then(|i| row.get(i)).and_then(Value::as_str).map(str::to_string);
                rows.iter()
                    .map(|row| Table {
                        database: s(row, d).unwrap_or_default(),
                        name: s(row, n).unwrap_or_default(),
                        kind: if s(row, k).as_deref() == Some("VIEW") { "view".into() } else { "table".into() },
                        rows: s(row, r).and_then(|v| v.parse().ok()),
                    })
                    .collect::<Vec<_>>()
            }
            Template::Mongodb => lines(&ran)
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .map(|v| Table {
                    database: v["database"].as_str().unwrap_or_default().to_string(),
                    name: v["name"].as_str().unwrap_or_default().to_string(),
                    kind: v["kind"].as_str().unwrap_or("collection").to_string(),
                    rows: v["rows"].as_u64(),
                })
                .collect(),
            Template::Rabbitmq => {
                let mut ls = lines(&ran);
                let vhost = ls.next().unwrap_or("/").to_string();
                ls.filter_map(|l| l.rsplit_once('\t'))
                    .map(|(name, n)| Table { database: vhost.clone(), name: name.to_string(), kind: "queue".into(), rows: n.trim().parse().ok() })
                    .collect()
            }
        };
        let cut = ran.over || tables.len() > MAX_TABLES;
        tables.truncate(MAX_TABLES);
        Ok(Tables { template: t.name(), tables, cut })
    }

    /// `GET …/template/tables/{table}/columns`: `table`'s columns in `database` (the app's when
    /// none: `MYSQL_DATABASE`, `MONGO_INITDB_DATABASE`), read as [`READER`] in the live instance as
    /// the tables are. MySQL's from `information_schema.columns` and `key_column_usage` (the names
    /// as hex literals, so nothing in one is SQL; a column in several foreign keys answers the
    /// first by name); MongoDB's the fields its first [`FIELD_SAMPLE`] documents have, with the
    /// types they hold there. Not audited, as the tables aren't: names, never rows. None for a
    /// table that isn't there.
    pub async fn template_columns(self: &Arc<Self>, service: &str, env: &str, table: &str, database: Option<&str>) -> Result<Columns> {
        if !name_ok(table) || database.is_some_and(|d| !name_ok(d)) {
            return Err(Error::BadRequest(format!("a table's and a database's names are 1–{MAX_NAME} bytes with no control character")));
        }
        let t = self.template_of(service).await?;
        let hex = |n: &str| format!("CONVERT(X'{}' USING utf8mb4)", n.bytes().map(|b| format!("{b:02x}")).collect::<String>());
        let (command, query) = match t {
            Template::Mysql => {
                let schema = database.map_or_else(|| "DATABASE()".to_string(), hex);
                (MYSQL, one_line(&format!("SELECT c.column_name AS `name`, c.column_key = 'PRI' AS `pk`, c.data_type IN ('binary', 'varbinary', 'tinyblob', 'blob', 'mediumblob', 'longblob') AS `bin`, c.column_type AS `type`, c.is_nullable = 'YES' AS `nullable`, k.referenced_table_schema AS `rdb`, k.referenced_table_name AS `rtable`, k.referenced_column_name AS `rcol` FROM information_schema.columns c LEFT JOIN information_schema.key_column_usage k ON k.table_schema = c.table_schema AND k.table_name = c.table_name AND k.column_name = c.column_name AND k.referenced_table_name IS NOT NULL AND k.constraint_name = (SELECT MIN(f.constraint_name) FROM information_schema.key_column_usage f WHERE f.table_schema = c.table_schema AND f.table_name = c.table_name AND f.column_name = c.column_name AND f.referenced_table_name IS NOT NULL) WHERE c.table_schema = {schema} AND c.table_name = {} ORDER BY c.ordinal_position LIMIT {}", hex(table), MAX_COLUMNS + 1)))
            }
            Template::Mongodb => (MONGO_FIELDS, serde_json::json!({ "collection": table, "database": database }).to_string()),
            Template::Rabbitmq => return Err(Error::BadRequest("RabbitMQ holds messages, not rows: a queue has no columns".into())),
        };
        let reader = self.reader(service, env, t).await?;
        let target = self.data_target(service, env).await?;
        let ran = self.run_data(&target.instance, command, &query, MAX_COLUMNS, &reader).await?;
        // (the column, binary)
        let read: Vec<(Field, bool)> = match t {
            Template::Mysql => mysql_xml(&ran.out, MAX_COLUMNS + 1).1.into_iter().filter_map(|r| mysql_field(&r)).collect(),
            _ => lines(&ran).filter_map(|l| serde_json::from_str::<(String, Vec<String>, bool)>(l).ok()).map(|f| (mongo_field(f), false)).collect(),
        };
        let cut = ran.over || read.len() > MAX_COLUMNS;
        let binary = read.iter().filter(|c| c.1).map(|c| c.0.name.clone()).collect();
        Ok(columns_and_key(t.name(), read.into_iter().map(|(f, _)| f).collect(), cut, (t == Template::Mongodb).then_some("_id"), binary))
    }

    /// `POST …/template/query`: `query`, or the saved query `saved` (audited by its id). Every
    /// run that reached the server is audited as `template.queried` by `actor`, whether it
    /// answered or failed (`failed`), never with the query or the server's words (they can echo
    /// it); one refused before it runs isn't.
    /// A run of `person`'s (none: a token of no one's) is kept in their history
    /// ([`crate::template_history`]), failed or not; a browse isn't (audited with `browse`). A
    /// linked Postgres' runs as `who` ([`crate::data_source`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn template_query(self: &Arc<Self>, service: &str, env: &str, ask: QueryAsk, actor: Option<String>, person: Option<String>, who: Option<Acting>) -> Result<Answer> {
        let limit = ask.limit.unwrap_or(DEFAULT_ROWS);
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{MAX_ROWS}")));
        }
        let (query, saved, source, browsed) = self.asked(service, env, ask, limit, who.as_ref()).await?;
        let more = audit_more(&saved, browsed);
        let began = Instant::now();
        let ran = match &source {
            Source::Template => self.run_query(service, env, &query, limit, actor, &more).await,
            Source::Pg(r) => self.pg_query(service, env, r, &query, limit, MAX_BYTES, &pg_asker(who)?, actor, &more).await,
        };
        // Not for an environment (or a link) that isn't there, or a caller it refused, nor a browse.
        if let Some(p) = person.filter(|_| !browsed && !matches!(ran, Err(Error::NotFound(_) | Error::Forbidden(_)))) {
            self.keep_query_run(service, env, &source, &p, &query, ran.as_ref().ok().map(|a| a.rows.len()), began.elapsed()).await;
        }
        let a = ran?;
        if let Some(saved) = &saved {
            self.refreshed(service, env, saved, Some(&a)).await;
        }
        Ok(a)
    }

    /// `POST …/template/query {format}`: the rows as a download, streamed past its first
    /// [`crate::template_stream::HEAD`] ([`crate::template_stream`]), all of them by default up
    /// to [`crate::template_stream::STREAM_ROWS`].
    pub async fn template_download(self: &Arc<Self>, service: &str, env: &str, ask: QueryAsk, actor: Option<String>, who: Option<Acting>) -> Result<crate::template_stream::Download> {
        use crate::template_stream::{HEAD, STREAM_ROWS};
        let limit = ask.limit.unwrap_or(STREAM_ROWS);
        if !(1..=STREAM_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{STREAM_ROWS} for a download")));
        }
        let (query, saved, source, browsed) = self.asked(service, env, ask, limit, who.as_ref()).await?;
        let more = audit_more(&saved, browsed);
        let d = match &source {
            Source::Template => self.stream_query(service, env, &query, limit, HEAD, actor, more, Box::new(())).await?,
            Source::Pg(r) => self.pg_download(service, env, r, &query, limit, &pg_asker(who)?, actor, more).await?,
        };
        if let Some(saved) = &saved {
            // Streamed past its head: too big to stand for its links' results.
            let whole = match &d {
                crate::template_stream::Download::Whole(a) => Some(a),
                crate::template_stream::Download::Streamed(_) => None,
            };
            self.refreshed(service, env, saved, whole).await;
        }
        Ok(d)
    }

    /// What a run asked for runs: its query on its `source`, its saved query (its text, id,
    /// version and source; a `source` beside it must be its own), or the read a browse stands for
    /// (at most `limit` rows: true last). Running a saved query here is its links' refresh
    /// ([`Apps::refreshed`]).
    async fn asked(self: &Arc<Self>, service: &str, env: &str, ask: QueryAsk, limit: usize, who: Option<&Acting>) -> Result<(String, Option<SavedQuery>, Source, bool)> {
        let source = Source::parse(ask.source.as_deref())?;
        match (ask.query, ask.saved, ask.browse) {
            (Some(query), None, None) => Ok((query, None, source, false)),
            // One more row than shown, so a cut says there are more.
            (None, None, Some(b)) => Ok((self.browse_query(service, env, &source, &b, limit + 1, who).await?, None, source, true)),
            (None, Some(id), None) => {
                let (sid, e) = (service.to_string(), env.to_string());
                let saved = self.db(move |s| s.saved_query(&sid, &e, &id)).await?;
                let its = Source::parse(Some(&saved.source))?;
                if ask.source.is_some() && its != source {
                    return Err(Error::BadRequest(format!("saved query {} runs on {}, not {}", saved.id, saved.source, source.key())));
                }
                Ok((saved.query.clone(), Some(saved), its, false))
            }
            _ => Err(Error::BadRequest("query is the read to run, saved a saved query's id, or browse a table to read: one of them".into())),
        }
    }

    /// `query` checked as a run checks it, as the client gets it (MySQL's on one line): the 400
    /// for one that doesn't only read, is too long or is for a RabbitMQ.
    pub(crate) async fn checked_query(self: &Arc<Self>, service: &str, query: &str) -> Result<(Template, String)> {
        if query.len() > MAX_QUERY {
            return Err(Error::BadRequest(format!("query is at most {} KiB", MAX_QUERY >> 10)));
        }
        let t = self.template_of(service).await?;
        let query = match t {
            Template::Mysql => one_line(&mysql_statement(query)?),
            Template::Mongodb => mongo_query(query)?,
            Template::Rabbitmq => return Err(Error::BadRequest("RabbitMQ holds messages, not rows: …/template/tables lists its queues, and `roll apps proxy` reaches its management UI".into())),
        };
        Ok((t, query))
    }

    /// One read run in `env`'s live instance as [`READER`], at most `limit` rows, audited with
    /// `more` beside what it answered.
    pub(crate) async fn run_query(self: &Arc<Self>, service: &str, env: &str, query: &str, limit: usize, actor: Option<String>, more: &[(&str, Value)]) -> Result<Answer> {
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{MAX_ROWS}")));
        }
        // Checked before anything wakes.
        let (t, query) = self.checked_query(service, query).await?;
        let audited = |mut data: Value| {
            for (k, v) in more {
                data[*k] = v.clone();
            }
            data
        };
        let reader = self.reader(service, env, t).await?;
        let target = self.data_target(service, env).await?;
        let began = Instant::now();
        let ran = self.run_data(&target.instance, if t == Template::Mysql { MYSQL } else { MONGO_QUERY }, &query, limit, &reader).await;
        let ran = match ran {
            Ok(ran) => ran,
            Err(e) => {
                self.audit("template.queried", service, env, actor, audited(serde_json::json!({ "template": t.name(), "failed": true }))).await;
                return Err(e);
            }
        };
        let (columns, mut rows, more) = match t {
            Template::Mysql => mysql_xml(&ran.out, limit + 1),
            _ => mongo_rows(&ran, limit + 1),
        };
        let cut = match () {
            _ if more || rows.len() > limit => Some(Cut::Rows),
            _ if ran.over => Some(Cut::Bytes),
            _ => None,
        };
        rows.truncate(limit);
        self.audit("template.queried", service, env, actor, audited(serde_json::json!({ "template": t.name(), "rows": rows.len(), "cut": cut, "failed": false }))).await;
        Ok(Answer { template: t.name(), columns, rows, cut, limit, took_ms: began.elapsed().as_millis() as u64 })
    }

    /// The service's template, or the 400 for one not made from a template.
    pub(crate) async fn template_of(self: &Arc<Self>, service: &str) -> Result<Template> {
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        match svc.template.as_deref() {
            Some(t) => Template::parse(t),
            None => Err(Error::BadRequest(format!("{} isn't made from a template: its data is its own app's to show", svc.name))),
        }
    }

    /// [`READER`]'s password in `env` (a sealed variable [`Apps::template_reader`] makes), or the 409
    /// saying it isn't there yet: never root in its place. RabbitMQ's tables need none
    /// (`rabbitmqctl` signs in with the Erlang cookie, and lists only).
    pub(crate) async fn reader(self: &Arc<Self>, service: &str, env: &str, t: Template) -> Result<String> {
        let Some(var) = t.reader_password() else { return Ok(String::new()) };
        let (svc, row) = self.service_env(service, env).await?;
        let (own, ..) = self.own_values(&svc, Some(&row)).await.map_err(|e| Error::Internal(format!("{}'s variables: {e:#}", svc.name)))?;
        own.get(var).filter(|v| !v.is_empty()).cloned().ok_or_else(|| Error::Conflict(no_reader(&svc.name, env)))
    }

    /// The template's instance running in `env`, woken first (as a shell's is), held until the
    /// target goes.
    pub(crate) async fn data_target(self: &Arc<Self>, service: &str, env: &str) -> Result<crate::shell::Target> {
        self.service_env(service, env).await?;
        self.shell_target(service, env, None).await
    }

    /// `command` in `instance` with the query (one line) and the limits in its environment,
    /// killed at [`TIMEOUT`]. The client's own error (the query's: a syntax error, a
    /// write refused) is a 400 with its words.
    async fn run_data(self: &Arc<Self>, instance: &str, command: &str, query: &str, limit: usize, reader: &str) -> Result<Ran> {
        let (limit, max) = (limit.to_string(), (MAX_BYTES + 1).to_string());
        let env = [("ROLL_QUERY", query), ("ROLL_LIMIT", limit.as_str()), ("ROLL_MAX", max.as_str()), ("ROLL_READ_PASSWORD", reader)];
        let o = self.deps.runtime.exec_output_env(instance, command, &env, TIMEOUT, MAX_BYTES + 1).await.map_err(|e| Error::Conflict(format!("the query didn't run: {e:#}")))?;
        let over = o.stdout.len() > MAX_BYTES;
        client_ended(o.code, &o.stderr, over)?;
        let mut out = o.stdout;
        out.truncate(MAX_BYTES);
        Ok(Ran { out, over })
    }
}

/// Who a linked Postgres' read runs as: the caller, or the 403 for a caller roll can't run it as.
pub(crate) fn pg_asker(who: Option<Acting>) -> Result<Acting> {
    who.ok_or_else(|| Error::Forbidden("a read on a linked roll Postgres runs as you, at your rights there: sign in, or use a token".into()))
}

/// A run's audit beside what it answered: a saved query's id and version, or `browse`.
fn audit_more(saved: &Option<SavedQuery>, browsed: bool) -> Vec<(&'static str, Value)> {
    let mut more = saved_audit(saved);
    if browsed {
        more.push(("browse", Value::Bool(true)));
    }
    more
}

/// A saved query's run's audit: its id and the version that ran.
pub(crate) fn saved_audit(saved: &Option<SavedQuery>) -> Vec<(&'static str, Value)> {
    saved.iter().flat_map(|s| [("saved", serde_json::json!(s.id)), ("version", serde_json::json!(s.version))]).collect()
}

/// How the client's run ended (`code` none: killed at [`TIMEOUT`]): the error for one that
/// failed. The client's own error (the query's: a syntax error, a write refused) is a 400 with its
/// words. With `over` (its output was cut), a client that ended on the cut is fine.
pub(crate) fn client_ended(code: Option<i32>, stderr: &[u8], over: bool) -> Result<()> {
    let Some(code) = code else {
        return Err(Error::Conflict(format!("the query ran past {} s and was stopped", TIMEOUT.as_secs())));
    };
    let stderr = String::from_utf8_lossy(stderr);
    // The client's own exit, beside `head`'s. One `head` cut off ends however it ends (mysql on
    // SIGPIPE, mongosh on its EPIPE): the rows before the cut are the answer.
    let client = stderr.lines().rev().find_map(|l| l.strip_prefix("roll-exit ")).and_then(|c| c.trim().parse::<i32>().ok()).unwrap_or(code);
    if code != 0 || !(client == 0 || over) {
        // The reader refused at sign-in (MySQL's 1045, mongosh's): not in the server yet, or
        // its password was set anew since the last deploy.
        if stderr.contains("ERROR 1045 (28000)") || stderr.contains("Authentication failed") {
            return Err(Error::Conflict(format!("{READER}, the account the data tab reads as, didn't sign in: roll sets it in the server when a deployment goes live, and the server hasn't it yet or its password changed since: redeploy, then try again")));
        }
        let why: String = stderr.lines().filter(|l| !l.starts_with("roll-exit ") && !l.contains("[Warning]")).collect::<Vec<_>>().join("\n").trim().chars().take(1000).collect();
        return Err(Error::BadRequest(if why.is_empty() { format!("the query failed (exit {client})") } else { why }));
    }
    Ok(())
}

/// An answer as CSV (RFC 4180): its columns, then its rows, every field quoted (a null is an
/// empty field, unquoted; MongoDB's other values their JSON). A field that a spreadsheet would
/// read as a formula (`=`, `+`, `-`, `@`, a tab or a carriage return first) starts with `'`
/// (OWASP's CSV injection), unless it's wholly a plain number (`-12.50`, `+3e5`): a number is
/// never a formula, and a `'` would make it text a SUM skips.
/// A cut answer ends with its `# roll: ` line ([`cut_line`]), as a streamed one does, so a reader
/// that never sees `X-Roll-Cut` (a spreadsheet's import, pandas) is told too.
pub fn csv(a: &Answer) -> String {
    let mut out = String::new();
    let header: Vec<Value> = a.columns.iter().map(|c| Value::String(c.clone())).collect();
    for row in std::iter::once(&header).chain(&a.rows) {
        csv_row(&mut out, row);
    }
    out.push_str(&cut_line(a.cut, a.limit, &[]));
    out
}

/// A CSV's last line when it was cut or left fields out (`left_out`: MongoDB fields that came
/// after a streamed file's header), else nothing: `# roll: …`. A field name is the data's, so it's
/// written so it can't end the line or start a cell (review 27, finding 1): its control characters,
/// `"`, `,` and `;` (a separator in some locales) as `\u{…}`, a `'` before one a spreadsheet would
/// read as a formula, at most [`CUT_NAME`] characters. The line is one cell: its parts and names
/// are joined with `. ` and ` | `, never a `,` or `;` (review 28), and it isn't quoted, so it still
/// starts with `#` (a reader's comment; no row does).
pub(crate) fn cut_line(cut: Option<Cut>, limit: usize, left_out: &[String]) -> String {
    use crate::template_stream::{MAX_ROW, STREAM_BYTES};
    let why = cut.map(|c| match c {
        Cut::Rows => format!("cut at {limit} rows: there are more"),
        Cut::Bytes => format!("cut at {} MiB of output (or a row past {} MiB): there are more", STREAM_BYTES >> 20, MAX_ROW >> 20),
        Cut::Stopped => format!("the query stopped before its end (it ran past {} s or failed): the rows read by then", TIMEOUT.as_secs()),
    });
    let name = |n: &String| {
        let mut out: String = n.chars().take(CUT_NAME).map(|c| if c.is_control() || matches!(c, '"' | ',' | ';') { c.escape_unicode().to_string() } else { c.to_string() }).collect();
        if out.starts_with(['=', '+', '-', '@']) {
            out.insert(0, '\'');
        }
        out
    };
    let fields = (!left_out.is_empty()).then(|| format!("fields that came after the first rows aren't in this file: {}", left_out.iter().map(name).collect::<Vec<_>>().join(" | ")));
    let words: Vec<String> = why.into_iter().chain(fields).collect();
    if words.is_empty() { String::new() } else { format!("# roll: {}\r\n", words.join(". ")) }
}

/// The most of a field name's characters a CSV's `# roll: ` line writes.
const CUT_NAME: usize = 100;

/// One CSV record of `row`, as [`csv`] writes them, its line ending with it.
pub(crate) fn csv_row(out: &mut String, row: &[Value]) {
    /// `[+-]?(digits[.digits*] | .digits)([eE][+-]?digits)?`, the whole field.
    fn number(t: &str) -> bool {
        let t = t.strip_prefix(['+', '-']).unwrap_or(t);
        let (mantissa, exp) = match t.find(['e', 'E']) {
            Some(i) => (&t[..i], Some(&t[i + 1..])),
            None => (t, None),
        };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let mantissa_ok = match mantissa.split_once('.') {
            Some((whole, frac)) => (digits(whole) && (frac.is_empty() || digits(frac))) || (whole.is_empty() && digits(frac)),
            None => digits(mantissa),
        };
        mantissa_ok && exp.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
    }
    fn field(out: &mut String, v: &Value) {
        let text = match v {
            Value::Null => return,
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        out.push('"');
        if text.starts_with(['=', '+', '-', '@', '\t', '\r']) && !number(&text) {
            out.push('\'');
        }
        out.push_str(&text.replace('"', "\"\""));
        out.push('"');
    }
    for (i, v) in row.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        field(out, v);
    }
    out.push_str("\r\n");
}

/// Why the data tab can't read `env` of `name` yet: [`READER`] isn't there.
fn no_reader(name: &str, env: &str) -> String {
    format!("the data tab reads as {READER}, an account that can only read, which roll makes in the server when a deployment goes live, and {env} of {name} hasn't one yet (or its password changed since): redeploy it, then try again")
}

/// `q` as `printf '%b'` gives it back, on one line: `\`, a line feed and a carriage return as
/// octal escapes of three digits after `\0` (`\0134`, `\0012`, `\0015`), which bash's and dash's
/// `printf` both take, so a digit after one is never read as part of it (review 25, finding 4).
/// (MongoDB's compact JSON has none of the last two, and its script reads it as it is.)
fn one_line(q: &str) -> String {
    q.replace('\\', "\\0134").replace('\n', "\\0012").replace('\r', "\\0015")
}

/// The 400 for a control character in a query (anything below U+0020 but a tab, line feed or
/// carriage return, and DEL): the `mysql` client and the server disagree on what one ends
/// (review 25, finding 1), and no query needs one.
fn refuse_control(q: &str) -> Result<()> {
    match q.chars().find(|c| c.is_ascii_control() && !matches!(c, '\t' | '\n' | '\r')) {
        Some(c) => Err(Error::BadRequest(format!("a control character (U+{:04X}) in the query: write it as an escape inside a string", c as u32))),
        None => Ok(()),
    }
}

/// Its whole lines (a line cut at [`MAX_BYTES`] left out).
fn lines(ran: &Ran) -> impl Iterator<Item = &str> {
    let text = std::str::from_utf8(&ran.out).unwrap_or_else(|e| std::str::from_utf8(&ran.out[..e.valid_up_to()]).unwrap_or_default());
    let text = match ran.over {
        true => text.rsplit_once('\n').map_or("", |(whole, _)| whole),
        false => text,
    };
    text.lines().filter(|l| !l.trim().is_empty())
}

/// MongoDB's documents as columns (their top-level fields, in the order they first come) and
/// rows, at most `most` of them; the third is always false (the script stops at the limit).
fn mongo_rows(ran: &Ran, most: usize) -> (Vec<String>, Vec<Vec<Value>>, bool) {
    let docs: Vec<Map<String, Value>> = lines(ran)
        .take(most)
        .map(|l| match serde_json::from_str::<Value>(l) {
            Ok(Value::Object(m)) => m,
            Ok(v) => Map::from_iter([("value".to_string(), v)]),
            Err(_) => Map::from_iter([("value".to_string(), Value::String(l.to_string()))]),
        })
        .collect();
    let mut columns: Vec<String> = Vec::new();
    for d in &docs {
        for k in d.keys() {
            if !columns.contains(k) {
                columns.push(k.clone());
            }
        }
    }
    let rows = docs.into_iter().map(|mut d| columns.iter().map(|c| d.remove(c).unwrap_or(Value::Null)).collect()).collect();
    (columns, rows, false)
}

/// mysql's `--xml` output as columns (the first row's fields) and rows, at most `most`, read as
/// far as it's whole: output cut short ends at the last whole row. A field that is
/// `xsi:nil="true"` is null; the third is whether there was a row past `most`.
pub(crate) fn mysql_xml(out: &[u8], most: usize) -> (Vec<String>, Vec<Vec<Value>>, bool) {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(out);
    let (mut columns, mut rows): (Vec<String>, Vec<Vec<Value>>) = (Vec::new(), Vec::new());
    let mut row: Option<Vec<(String, Value)>> = None;
    // The field being read: its name, and its text so far (none: nil).
    let mut field: Option<(String, Option<String>)> = None;
    let attrs = |e: &quick_xml::events::BytesStart| {
        let (mut name, mut nil) = (String::new(), false);
        for a in e.attributes().flatten() {
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default();
            match a.key.as_ref() {
                b"name" => name = v,
                b"xsi:nil" => nil = v == "true",
                _ => {}
            }
        }
        (name, nil)
    };
    while let Ok(ev) = reader.read_event() {
        match ev {
            Event::Start(e) if e.local_name().as_ref() == b"row" => row = Some(Vec::new()),
            Event::Start(e) if e.local_name().as_ref() == b"field" && row.is_some() => {
                let (name, nil) = attrs(&e);
                field = Some((name, (!nil).then(String::new)));
            }
            Event::Empty(e) if e.local_name().as_ref() == b"field" => {
                let (name, nil) = attrs(&e);
                if let Some(r) = row.as_mut() {
                    r.push((name, if nil { Value::Null } else { Value::String(String::new()) }));
                }
            }
            Event::Text(t) => {
                if let Some((_, Some(s))) = field.as_mut() {
                    s.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Event::CData(t) => {
                if let Some((_, Some(s))) = field.as_mut() {
                    s.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Event::GeneralRef(r) => {
                let c: Option<String> = match r.is_char_ref() {
                    true => r.resolve_char_ref().ok().flatten().map(String::from),
                    false => match r.decode().ok().as_deref() {
                        Some("amp") => Some("&".into()),
                        Some("lt") => Some("<".into()),
                        Some("gt") => Some(">".into()),
                        Some("quot") => Some("\"".into()),
                        Some("apos") => Some("'".into()),
                        _ => None,
                    },
                };
                if let (Some((_, Some(s))), Some(c)) = (field.as_mut(), c) {
                    s.push_str(&c);
                }
            }
            Event::End(e) if e.local_name().as_ref() == b"field" => {
                if let (Some(r), Some((name, v))) = (row.as_mut(), field.take()) {
                    r.push((name, v.map_or(Value::Null, Value::String)));
                }
            }
            Event::End(e) if e.local_name().as_ref() == b"row" => {
                let Some(r) = row.take() else { continue };
                if rows.len() == most {
                    return (columns, rows, true);
                }
                if rows.is_empty() {
                    columns = r.iter().map(|(n, _)| n.clone()).collect();
                }
                rows.push(r.into_iter().map(|(_, v)| v).collect());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    (columns, rows, false)
}

/// The words a statement that reads starts with.
const READS: [&str; 8] = ["SELECT", "WITH", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "TABLE", "VALUES"];

/// A MySQL statement to run, or the 400 saying why not: one statement (a `;` only at its end)
/// starting with a word that reads ([`READS`]); nothing that writes a file (`INTO OUTFILE`,
/// `DUMPFILE`), no `/*! … */` (MySQL runs what's in it), and nothing the client would take as
/// its own command (a `\` outside a string, `delimiter`, a line starting with `charset`).
/// The session's `READ ONLY` refuses what's left that writes (a `WITH … DELETE`). Its trailing
/// `;` goes.
pub fn mysql_statement(q: &str) -> Result<String> {
    let bad = |why: &str| Err(Error::BadRequest(format!("{why}: the data tab runs one statement that reads (SELECT, SHOW, DESCRIBE, EXPLAIN, WITH … SELECT); `roll apps proxy` reaches the server for anything else")));
    refuse_control(q)?;
    let b = q.as_bytes();
    let (mut i, mut first, mut end) = (0, None::<String>, None::<usize>);
    // Only spaces since the line's start (a word there could be the client's `delimiter`).
    let mut line_start = true;
    while i < b.len() {
        let c = b[i];
        if end.is_some() && !c.is_ascii_whitespace() && !matches!(c, b'#' | b'-' | b'/') {
            return bad("more than one statement");
        }
        match c {
            b'\n' => {
                line_start = true;
                i += 1;
                continue;
            }
            b'\'' | b'"' | b'`' => {
                if end.is_some() {
                    return bad("more than one statement");
                }
                let mut j = i + 1;
                loop {
                    match b.get(j) {
                        None => return bad("a quote that isn't closed"),
                        Some(b'\\') if c != b'`' => j += 2,
                        Some(&x) if x == c && b.get(j + 1) == Some(&c) => j += 2,
                        Some(&x) if x == c => break,
                        Some(_) => j += 1,
                    }
                }
                i = j + 1;
            }
            b'#' => i = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |n| i + n),
            // The client's rule (`my_isspace` after `--`; the control characters it'd disagree on
            // with the server are refused above).
            b'-' if b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|x| matches!(x, b' ' | b'\t' | b'\n' | b'\r')) => {
                i = b[i..].iter().position(|&x| x == b'\n').map_or(b.len(), |n| i + n);
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                if b.get(i + 2) == Some(&b'!') {
                    return bad("a /*! … */ comment (MySQL runs what's in it)");
                }
                i = match q[i + 2..].find("*/") {
                    Some(n) => i + 2 + n + 2,
                    None => return bad("a comment that isn't closed"),
                };
            }
            b'\\' => return bad("a \\ outside a string (the client's own commands)"),
            b';' => {
                if end.is_some() {
                    return bad("more than one statement");
                }
                end = Some(i);
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                if end.is_some() {
                    return bad("more than one statement");
                }
                let n = b[i..].iter().position(|x| !(x.is_ascii_alphanumeric() || matches!(x, b'_' | b'$'))).unwrap_or(b.len() - i);
                let word = q[i..i + n].to_ascii_uppercase();
                if word == "DELIMITER" || (line_start && word == "CHARSET") {
                    return bad("DELIMITER, or a line starting with CHARSET (the client's own commands)");
                }
                if word == "OUTFILE" || word == "DUMPFILE" {
                    return bad("INTO OUTFILE and DUMPFILE write files");
                }
                if first.is_none() {
                    if !READS.contains(&word.as_str()) {
                        return bad(&format!("{word} doesn't only read"));
                    }
                    first = Some(word);
                }
                i += n;
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            _ => {
                if end.is_some() {
                    return bad("more than one statement");
                }
                i += 1;
            }
        }
        line_start = false;
    }
    if first.is_none() {
        return bad("no statement");
    }
    // On a line of its own: a statement ending in a `--` comment still ends.
    Ok(format!("{}\n", &q[..end.unwrap_or(q.len())]))
}

/// The keys a MongoDB query may have: `find`'s and `aggregate`'s that read.
const FIND_KEYS: [&str; 7] = ["find", "filter", "projection", "sort", "skip", "limit", "database"];
const AGGREGATE_KEYS: [&str; 3] = ["aggregate", "pipeline", "database"];

/// A MongoDB query to run, as one line of JSON, or the 400 saying why not: an object naming a
/// collection by `find` (with `filter`, `projection`, `sort`, `skip`, `limit`) or `aggregate`
/// (with `pipeline`), and optionally its `database`; no `$out` or `$merge` anywhere in it.
/// Values may be relaxed Extended JSON (`{"$oid": …}`, `{"$date": …}`).
pub fn mongo_query(q: &str) -> Result<String> {
    refuse_control(q)?;
    let bad = |why: String| Err(Error::BadRequest(format!("{why}: a MongoDB query is {{\"find\": \"<collection>\", \"filter\": {{…}}, \"projection\": {{…}}, \"sort\": {{…}}, \"skip\": n, \"limit\": n}} or {{\"aggregate\": \"<collection>\", \"pipeline\": […]}}, with \"database\" if it isn't the app's")));
    let v: Value = match serde_json::from_str(q) {
        Ok(v) => v,
        Err(e) => return bad(format!("not JSON ({e})")),
    };
    let Some(m) = v.as_object() else { return bad("not an object".into()) };
    let keys: &[&str] = match (m.get("find"), m.get("aggregate")) {
        (Some(Value::String(c)), None) if !c.is_empty() => &FIND_KEYS,
        (None, Some(Value::String(c))) if !c.is_empty() => {
            if !m.get("pipeline").is_some_and(|p| p.as_array().is_some_and(|a| a.iter().all(Value::is_object))) {
                return bad("an aggregate's pipeline is a list of stages".into());
            }
            &AGGREGATE_KEYS
        }
        _ => return bad("neither find nor aggregate names a collection".into()),
    };
    if let Some(k) = m.keys().find(|k| !keys.contains(&k.as_str())) {
        return bad(format!("{k} isn't one it takes"));
    }
    if m.get("database").is_some_and(|d| !d.as_str().is_some_and(|d| !d.is_empty())) {
        return bad("database is a name".into());
    }
    fn writes(v: &Value) -> bool {
        match v {
            Value::Object(m) => m.iter().any(|(k, v)| k == "$out" || k == "$merge" || writes(v)),
            Value::Array(a) => a.iter().any(writes),
            _ => false,
        }
    }
    if writes(&v) {
        return bad("$out and $merge write".into());
    }
    Ok(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_one_statement_that_reads_runs() {
        let ok = |q: &str| mysql_statement(q).map_err(|e| e.to_string());
        assert_eq!(ok("select * from t;").unwrap(), "select * from t\n");
        assert_eq!(ok("SELECT ';' AS x, `a;b` -- done;\n").unwrap(), "SELECT ';' AS x, `a;b` -- done;\n\n");
        assert!(ok("(SELECT 1) UNION (SELECT 2)").is_ok() && ok("WITH x AS (SELECT 1) SELECT * FROM x").is_ok() && ok("show tables").is_ok());
        for q in [
            "delete from t",
            "select 1; drop table t",
            "select 1;;",
            "select 'it''s'; update t set a = 1",
            "select 1 /*!; drop table t */",
            "select 1 into outfile '/tmp/x'",
            "select 1\n\\! ls",
            "select 1\ndelimiter //",
            "SELECT 1 --\u{1} ;SET SESSION TRANSACTION READ WRITE;DROP DATABASE app;",
            "select 1 --\u{7f} ; drop table t",
            "select '\u{b}'",
            "select 'unclosed",
            "-- nothing",
            "/* x */ insert into t values (1)",
        ] {
            assert!(ok(q).is_err(), "{q}");
        }
    }

    #[test]
    fn mysql_xml_keeps_null_apart_and_stops_at_a_cut() {
        let out = br#"<?xml version="1.0"?>
<resultset statement="select" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <row>
	<field name="id">1</field>
	<field name="v" xsi:nil="true" />
	<field name="s">NULL &amp; &lt;b&gt;</field>
  </row>
  <row>
	<field name="id">2</field>
	<field name="v"></field>
	<field name="s">x</field>
  </row>
  <row>
	<field name="id">3</fi"#;
        let (cols, rows, more) = mysql_xml(out, 10);
        assert_eq!(cols, ["id", "v", "s"]);
        assert_eq!(rows, vec![vec![json!("1"), Value::Null, json!("NULL & <b>")], vec![json!("2"), json!(""), json!("x")]]);
        assert!(!more);
        assert!(mysql_xml(out, 1).2);
        assert!(mongo_query(r#"{"aggregate": "t", "pipeline": [{"$match": {}}, {"$out": "x"}]}"#).is_err());
        assert!(mongo_query(r#"{"find": "t", "filter": {"_id": {"$oid": "65a000000000000000000000"}}}"#).is_ok());
        assert!(mongo_query("{\"find\": \"t\",\u{1}\"filter\": {}}").is_err());
    }
}
