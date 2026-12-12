//! A template database's rows without a client (docs/apps/README.md, "Data tab"; Railway's Data
//! tab, Heroku's Dataclips): `GET …/template/tables` lists a MySQL's tables, a MongoDB's
//! collections or a RabbitMQ's queues, and `POST …/template/query` runs one read in the
//! environment's live instance, as its backups' dumps run there ([`crate::template`]).
//!
//! Nothing goes on a command line: the server's password is the instance's own environment's
//! (`MYSQL_PWD="$MYSQL_ROOT_PASSWORD"`, mongosh signing in from `process.env`), and the query is
//! in the exec's environment (a 0600 env file, [`crate::runtime::Runtime::exec_output_env`]), on
//! one line, and reaches the client on its stdin (MySQL's, through the shell's own `printf`) or
//! in its script's environment (mongosh's). Reads only: MySQL takes one statement that reads, in a session that is
//! `READ ONLY`; MongoDB a `find` or an `aggregate` with no `$out` or `$merge`. An answer holds
//! at most [`MAX_ROWS`] rows and [`MAX_BYTES`] of the client's output, and says what was cut; the
//! output is cut in the instance (`head -c`), so a big table stops streaming there, and parsed
//! only as far as it goes.

use crate::template::Template;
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
/// A query is stopped (killed in the instance) after this.
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// The longest query taken (escaped, it stays under Linux's 128 KiB for one variable).
pub const MAX_QUERY: usize = 16 << 10;
/// The most tables (collections, queues) listed.
pub const MAX_TABLES: usize = 1000;

/// `POST …/template/query`'s body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryAsk {
    pub query: String,
    pub limit: Option<usize>,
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
    /// [`MAX_BYTES`]: the rows before it), or none.
    pub cut: Option<Cut>,
    pub limit: usize,
    pub took_ms: u64,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    Rows,
    Bytes,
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
    /// MySQL's schema, MongoDB's database (RabbitMQ's queues: the vhost).
    pub database: String,
    pub name: String,
    /// `table`, `view` (MySQL, MongoDB), `collection` (MongoDB) or `queue` (RabbitMQ).
    pub kind: String,
    /// Its rows (an estimate: MySQL's `table_rows`, MongoDB's `estimatedDocumentCount`), or a
    /// queue's messages; none for a view.
    pub rows: Option<u64>,
}

/// mysql as root on the instance's own password, reading its statement from stdin (`--binary-mode`:
/// none of the client's own commands but `delimiter`, which [`mysql_statement`] refuses), in a
/// session that only reads (set again on a reconnect, which is off anyway). XML keeps a NULL
/// apart from the string `NULL`.
const MYSQL: &str = concat!(
    "r() { MYSQL_PWD=\"$MYSQL_ROOT_PASSWORD\" mysql -uroot --xml --quick --binary-mode --binary-as-hex --skip-reconnect ",
    "--init-command='SET SESSION TRANSACTION READ ONLY' ${MYSQL_DATABASE:+-D\"$MYSQL_DATABASE\"}; }; ",
    "{ printf '%b' \"$ROLL_QUERY\" | r; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"",
);

/// mongosh as root, signed in from its script (the instance's own `MONGO_INITDB_ROOT_*`), the
/// query decoded there; one relaxed Extended JSON document a line.
const MONGO_QUERY: &str = concat!(
    "{ mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(e.MONGO_INITDB_ROOT_USERNAME, e.MONGO_INITDB_ROOT_PASSWORD);
const q = EJSON.parse(e.ROLL_QUERY);
const n = Number(e.ROLL_LIMIT) + 1;
const d = db.getSiblingDB(q.database || e.MONGO_INITDB_DATABASE || \"app\");
let c;
if (q.find !== undefined) {
  c = d.getCollection(q.find).find(q.filter || {}, q.projection || {});
  if (q.sort) c = c.sort(q.sort);
  if (q.skip) c = c.skip(q.skip);
  c = c.limit(Math.min(q.limit || n, n));
} else {
  c = d.getCollection(q.aggregate).aggregate([...q.pipeline, { $limit: n }]);
}
while (c.hasNext()) print(EJSON.stringify(c.next(), { relaxed: true }));
'; echo \"roll-exit $?\" >&2; } | head -c \"$ROLL_MAX\"",
);

/// Every database's collections but MongoDB's own (`admin`, `config`, `local`, `system.*`).
const MONGO_TABLES: &str = "{ mongosh --quiet --norc mongodb://127.0.0.1:27017/admin --eval '
const e = process.env;
db.getSiblingDB(\"admin\").auth(e.MONGO_INITDB_ROOT_USERNAME, e.MONGO_INITDB_ROOT_PASSWORD);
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
        let target = self.data_target(service, env).await?;
        let (command, query) = match t {
            Template::Mysql => (MYSQL, one_line(MYSQL_TABLES)),
            Template::Mongodb => (MONGO_TABLES, String::new()),
            Template::Rabbitmq => (RABBITMQ_TABLES, String::new()),
        };
        let ran = self.run_data(&target.instance, command, &query, MAX_TABLES).await?;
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

    /// `POST …/template/query`.
    pub async fn template_query(self: &Arc<Self>, service: &str, env: &str, ask: QueryAsk) -> Result<Answer> {
        let limit = ask.limit.unwrap_or(DEFAULT_ROWS);
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{MAX_ROWS}")));
        }
        if ask.query.len() > MAX_QUERY {
            return Err(Error::BadRequest(format!("query is at most {} KiB", MAX_QUERY >> 10)));
        }
        let t = self.template_of(service).await?;
        // Checked before anything wakes.
        let query = match t {
            Template::Mysql => one_line(&mysql_statement(&ask.query)?),
            Template::Mongodb => mongo_query(&ask.query)?,
            Template::Rabbitmq => return Err(Error::BadRequest("RabbitMQ holds messages, not rows: …/template/tables lists its queues, and `roll apps proxy` reaches its management UI".into())),
        };
        let target = self.data_target(service, env).await?;
        let began = Instant::now();
        let ran = self.run_data(&target.instance, if t == Template::Mysql { MYSQL } else { MONGO_QUERY }, &query, limit).await?;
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
        Ok(Answer { template: t.name(), columns, rows, cut, limit, took_ms: began.elapsed().as_millis() as u64 })
    }

    /// The service's template, or the 400 for one not made from a template.
    async fn template_of(self: &Arc<Self>, service: &str) -> Result<Template> {
        let sid = service.to_string();
        let svc = self.db(move |s| s.service(&sid)).await?;
        match svc.template.as_deref() {
            Some(t) => Template::parse(t),
            None => Err(Error::BadRequest(format!("{} isn't made from a template: its data is its own app's to show", svc.name))),
        }
    }

    /// The template's instance running in `env`, woken first (as a shell's is), held until the
    /// target goes.
    async fn data_target(self: &Arc<Self>, service: &str, env: &str) -> Result<crate::shell::Target> {
        self.service_env(service, env).await?;
        self.shell_target(service, env, None).await
    }

    /// `command` in `instance` with the query (one line) and the limits in its environment,
    /// killed at [`TIMEOUT`]. The client's own error (the query's: a syntax error, a
    /// write refused) is a 400 with its words.
    async fn run_data(self: &Arc<Self>, instance: &str, command: &str, query: &str, limit: usize) -> Result<Ran> {
        let (limit, max) = (limit.to_string(), (MAX_BYTES + 1).to_string());
        let env = [("ROLL_QUERY", query), ("ROLL_LIMIT", limit.as_str()), ("ROLL_MAX", max.as_str())];
        let o = self.deps.runtime.exec_output_env(instance, command, &env, TIMEOUT, MAX_BYTES + 1).await.map_err(|e| Error::Conflict(format!("the query didn't run: {e:#}")))?;
        let Some(code) = o.code else {
            return Err(Error::Conflict(format!("the query ran past {} s and was stopped", TIMEOUT.as_secs())));
        };
        let stderr = String::from_utf8_lossy(&o.stderr);
        // The client's own exit, beside `head`'s. One `head` cut off ends however it ends (mysql on
        // SIGPIPE, mongosh on its EPIPE): the rows before the cut are the answer.
        let client = stderr.lines().rev().find_map(|l| l.strip_prefix("roll-exit ")).and_then(|c| c.trim().parse::<i32>().ok()).unwrap_or(code);
        let over = o.stdout.len() > MAX_BYTES;
        if code != 0 || !(client == 0 || over) {
            let why: String = stderr.lines().filter(|l| !l.starts_with("roll-exit ") && !l.contains("[Warning]")).collect::<Vec<_>>().join("\n").trim().chars().take(1000).collect();
            return Err(Error::BadRequest(if why.is_empty() { format!("the query failed (exit {client})") } else { why }));
        }
        let mut out = o.stdout;
        out.truncate(MAX_BYTES);
        Ok(Ran { out, over })
    }
}

/// `q` as `printf '%b'` gives it back, on one line: `\`, a line feed and a carriage return as
/// octal escapes (`\0134`, `\012`, `\015`), which bash's and dash's `printf` both take. (MongoDB's
/// compact JSON has none of the last two, and its script reads it as it is.)
fn one_line(q: &str) -> String {
    q.replace('\\', "\\0134").replace('\n', "\\012").replace('\r', "\\015")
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
fn mysql_xml(out: &[u8], most: usize) -> (Vec<String>, Vec<Vec<Value>>, bool) {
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
    loop {
        let Ok(ev) = reader.read_event() else { break };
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
    if q.contains('\0') {
        return bad("a NUL in the query");
    }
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
            b'-' if b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|x| x.is_ascii_whitespace() || x.is_ascii_control()) => {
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
    }
}
