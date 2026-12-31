//! roll mysql beside the real MySQL 8.4.13: scripts in `tests/compat/sql`, each with the real
//! server's recorded answers in the `.rec` beside it (rows, columns, affected rows, warnings,
//! errors). What doesn't pass yet is in `tests/compat/pending.txt`, which may only shrink.
//!
//! ```text
//! ROLL_COMPAT=record ROLL_COMPAT_URL=mysql://root@127.0.0.1:3307   the real server: writes the records
//! ROLL_COMPAT=verify ROLL_COMPAT_URL=…    the real server again: every answer as recorded
//! ROLL_COMPAT=check                       roll mysql, in this process: right, or in pending.txt. The same as saying nothing
//! ROLL_COMPAT=accept                      the same, then writes pending.txt and STATUS.md
//! ROLL_COMPAT=params ROLL_COMPAT_URL=…    both servers, each statement prepared and its literals as parameters
//! ROLL_COMPAT_NUMBERS=doubles             how those send numbers: typed as Go and Java, texts as PHP, doubles as Node's
//!                                         older drivers (MySQL refuses those in a LIMIT)
//! ROLL_COMPAT_URL=a,b,c                   several servers share the scripts: faster
//! ROLL_COMPAT_ONLY=ddl/                   only scripts whose path contains one of these (a,b)
//! ```
//!
//! With an URL each of these drops every database and user of that server.
//!
//! Both servers are asked over MySQL's protocol, so that what is compared is what a client gets.

#[path = "compat/ours.rs"]
mod ours;
#[path = "compat/params.rs"]
mod params;
#[path = "compat/script.rs"]
mod script;
#[path = "compat/target.rs"]
mod target;

use params::Numbers;
use script::{Kind, Statement};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use target::{Reply, Session};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compat")
}

/// Every script's name (`ddl/tables`) and path.
fn scripts() -> Vec<(String, PathBuf)> {
    let only = std::env::var("ROLL_COMPAT_ONLY").unwrap_or_default();
    let (mut out, mut dirs) = (Vec::new(), vec![root().join("sql")]);
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "sql") {
                let name = path.strip_prefix(root().join("sql")).unwrap().with_extension("");
                let name = name.to_str().unwrap().to_string();
                if only.split(',').any(|o| name.contains(o)) {
                    out.push((name, path));
                }
            }
        }
    }
    out.sort();
    out
}

enum Slot {
    Idle(Session),
    Busy(tokio::task::JoinHandle<(Session, Reply)>),
}

/// Plays a script on a server that `target::reset` has just emptied.
async fn play(url: &str, statements: &[Statement], numbers: Option<Numbers>) -> Vec<Reply> {
    let said = |s: &str| Reply { text: format!("  {s}\n"), meta: String::new() };
    let mut sessions: HashMap<String, Slot> = HashMap::new();
    let mut out = Vec::new();
    for s in statements {
        let mut job = match (sessions.remove(&s.session), s.kind) {
            (Some(Slot::Idle(session)), Kind::Leaves) => {
                session.leave().await;
                out.push(said("left"));
                continue;
            }
            (None, Kind::Leaves) => {
                out.push(said("left"));
                continue;
            }
            (Some(Slot::Busy(job)), Kind::Finishes) => job,
            // The server let through what the script says has to wait, or the other way round.
            (Some(Slot::Busy(job)), _) => {
                sessions.insert(s.session.clone(), Slot::Busy(job));
                out.push(said("still waits for its last answer"));
                continue;
            }
            (slot, Kind::Finishes) => {
                sessions.extend(slot.map(|slot| (s.session.clone(), slot)));
                out.push(said("has nothing to finish"));
                continue;
            }
            (slot, Kind::Run | Kind::Waits) => {
                let mut session = match slot {
                    Some(Slot::Idle(session)) => session,
                    _ => match target::connect(url, "test").await {
                        Ok(session) => session,
                        Err(e) => {
                            out.push(said(&format!("no connection: {e}")));
                            continue;
                        }
                    },
                };
                let s = s.clone();
                tokio::spawn(async move {
                    let mut why = String::new();
                    let given = s.with.clone().map(|values| (s.sql.clone(), values));
                    if let Some((sql, values)) = given.or_else(|| params::parameters(&s.sql, numbers?)) {
                        match session.execute(&sql, values, &s.volatile, s.ordered).await {
                            Ok(reply) if numbers.is_none() => return (session, reply),
                            Ok(reply) => return (session, Reply { text: format!("{}  prepared: {sql}\n", reply.text), ..reply }),
                            // (Where a parameter can't be, both ask the statement as it is.)
                            Err(e) => why = format!("  not prepared: {e}\n"),
                        }
                    }
                    let mut reply = session.run(&s.sql, &s.volatile, s.ordered, s.unasked).await;
                    reply.text += &why;
                    (session, reply)
                })
            }
        };
        // What finishes was waiting for a lock that is free now.
        let limit = match s.kind {
            Kind::Waits => 300,
            Kind::Finishes => 5_000,
            _ => 60_000,
        };
        let slot = match tokio::time::timeout(Duration::from_millis(limit), &mut job).await {
            Ok(done) => {
                let (session, reply) = done.expect("the session's task");
                out.push(reply);
                Slot::Idle(session)
            }
            Err(_) => {
                out.push(said(if s.kind == Kind::Waits { "waits" } else { "no answer in time" }));
                Slot::Busy(job)
            }
        };
        sessions.insert(s.session.clone(), slot);
    }
    for slot in sessions.into_values() {
        match slot {
            Slot::Idle(session) => session.leave().await,
            Slot::Busy(job) => job.abort(),
        }
    }
    out
}

fn write_record(statements: &[Statement], replies: &[Reply]) -> String {
    let mut out = String::new();
    for (s, r) in statements.iter().zip(replies) {
        let sql = s.sql.split_whitespace().collect::<Vec<_>>().join(" ");
        let head: String = sql.chars().take(100).collect();
        let _ = write!(out, ">>> {} {} {head}\n{}{}", s.id, s.session, r.meta, r.text);
    }
    out
}

fn read_record(text: &str) -> Vec<(String, Reply)> {
    let mut out: Vec<(String, Reply)> = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(head) = line.strip_prefix(">>> ") {
            out.push((head.split(' ').next().unwrap().to_string(), Reply::default()));
        } else {
            let reply = &mut out.last_mut().expect("a record starts with >>>").1;
            if line.starts_with("# ") { &mut reply.meta } else { &mut reply.text }.push_str(line);
        }
    }
    out
}

/// The record of a script, or why it has to be recorded again.
fn recorded(path: &Path, statements: &[Statement]) -> Result<Vec<Reply>, String> {
    let text = std::fs::read_to_string(path.with_extension("rec")).map_err(|e| format!("no record: {e}"))?;
    let record = read_record(&text);
    if !record.iter().map(|r| &r.0).eq(statements.iter().map(|s| &s.id)) {
        return Err("the script changed after its record".into());
    }
    Ok(record.into_iter().map(|r| r.1).collect())
}

/// The lines of `before_on.txt`: `script, script | what`.
fn before_on() -> Vec<(Vec<String>, String)> {
    let text = std::fs::read_to_string(root().join("before_on.txt")).unwrap();
    let line = |l: &str| {
        let (scripts, what) = l.split_once(" | ").unwrap_or_else(|| panic!("before_on.txt: {l}"));
        (scripts.split(", ").map(str::to_string).collect(), what.to_string())
    };
    text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(line).collect()
}

#[test]
fn what_is_to_be_right_is_asked_by_a_script() {
    for (scripts, what) in before_on() {
        for s in scripts {
            assert!(root().join("sql").join(&s).with_extension("sql").exists(), "{s}: {what}");
        }
    }
}

#[test]
fn every_script_has_its_record() {
    let stale: Vec<String> = scripts()
        .into_iter()
        .filter_map(|(name, path)| {
            let statements = script::parse(&std::fs::read_to_string(&path).unwrap());
            recorded(&path, &statements).err().map(|why| format!("{name}: {why}"))
        })
        .collect();
    let recording = std::env::var("ROLL_COMPAT").is_ok_and(|m| m == "record");
    assert!(recording || stale.is_empty(), "record these (ROLL_COMPAT=record):\n{}", stale.join("\n"));
}

/// What needs no server: the parser refuses what MySQL called a syntax error, in its words, and
/// reads everything else.
#[test]
fn the_parser_reads_what_the_server_reads() {
    let (mut wrong, mut read) = (Vec::new(), 0);
    for (name, path) in scripts() {
        let statements = script::parse(&std::fs::read_to_string(&path).unwrap());
        let Ok(record) = recorded(&path, &statements) else { continue };
        let mut modes: HashMap<String, mysql_parser::Mode> = HashMap::new();
        for (s, was) in statements.iter().zip(record).filter(|(s, _)| !s.sql.is_empty() && !s.sql.starts_with("PREPARE")) {
            let mode = modes.entry(s.session.clone()).or_default();
            let refused = was.text.strip_prefix("  error 1064 42000 ").map(str::trim_end);
            // (FULLTEXT's own language has syntax errors of its own, when it runs.)
            // (And what a table may not be partitioned by is the engine's to say.)
            let refused = refused.filter(|e| !["syntax error, unexpected", "Constant, random or timezone-dependent"].iter().any(|s| e.starts_with(s)));
            let ours = mysql_parser::parse(s.sql.as_bytes(), mode).err();
            let said = ours.map(|e| target::escape(e.message.as_bytes()));
            read += 1;
            if said.as_deref() != refused && !(said.is_some() && was.text.starts_with("  error ") && refused.is_none()) {
                wrong.push(format!("{name}: {}\n  MySQL: {}\n  here:  {}", s.sql, refused.unwrap_or("reads it"), said.as_deref().unwrap_or("reads it")));
            }
            let upper = s.sql.to_uppercase();
            if upper.starts_with("SET") && upper.contains("SQL_MODE") && was.text.starts_with("  ok") {
                mode.ansi_quotes = upper.contains("ANSI_QUOTES");
                mode.pipes_as_concat = upper.contains("PIPES_AS_CONCAT");
                mode.no_backslash_escapes = upper.contains("NO_BACKSLASH_ESCAPES");
            }
        }
    }
    assert!(read > 3_000 || std::env::var("ROLL_COMPAT_ONLY").is_ok(), "only {read} statements have a record");
    assert!(wrong.is_empty(), "{} of {read}:\n{}", wrong.len(), wrong.join("\n"));
}

/// Which parts of `# name type(length,decimals) charset n flags… from table` differ, over all columns.
fn columns_differ(was: &str, is: &str) -> String {
    if was.lines().count() != is.lines().count() {
        return "how many".into();
    }
    let mut parts = BTreeSet::new();
    for (was, is) in was.lines().zip(is.lines()).filter(|(was, is)| was != is) {
        let split = |line: &str| -> Option<(String, String, String, BTreeSet<String>, String)> {
            let (rest, table) = line.rsplit_once(" from ").unwrap_or((line, ""));
            let at = rest.rfind("(")?;
            let kind = rest[..at].rsplit(' ').next()?.to_string();
            let (size, flags) = rest[at..].split_once(')')?;
            let mut flags: Vec<String> = flags.split_whitespace().map(str::to_string).collect();
            let charset = if flags.first().is_some_and(|f| f == "charset") { flags.drain(..2).nth(1)? } else { String::new() };
            Some((kind, size.to_string(), charset, flags.into_iter().collect(), table.to_string()))
        };
        let (Some(a), Some(b)) = (split(was), split(is)) else {
            parts.insert("unread".to_string());
            continue;
        };
        if a.0 != b.0 {
            parts.insert(format!("type {} is {}", a.0, b.0));
            continue;
        }
        parts.extend((a.1 != b.1).then(|| format!("length of {}", a.0)));
        parts.extend((a.2 != b.2).then(|| "charset".to_string()));
        parts.extend(a.3.difference(&b.3).map(|f| format!("no {f}")));
        parts.extend(b.3.difference(&a.3).map(|f| format!("extra {f}")));
        parts.extend((a.4 != b.4).then(|| "table".to_string()));
    }
    let more = if parts.len() > 3 { ", …" } else { "" };
    parts.into_iter().take(3).collect::<Vec<_>>().join(", ") + more
}

fn answers_differ(was: &str, is: &str) -> String {
    let side = |l: &str| ["  warning ", "  note "].iter().any(|p| l.starts_with(p));
    let of = |text: &str, warnings: bool| -> Vec<String> { text.lines().filter(|l| side(l) == warnings).map(str::to_string).collect() };
    let (a, b) = (of(was, false), of(is, false));
    let first = |v: &[String], p: &str| v.iter().find(|l| l.starts_with(p)).cloned();
    if a == b {
        let codes = |text| of(text, true).iter().map(|l| l.split_whitespace().nth(1).unwrap_or("").to_string()).collect::<BTreeSet<_>>();
        let (a, b) = (codes(was), codes(is));
        let (less, more): (Vec<_>, Vec<_>) = (a.difference(&b).cloned().collect(), b.difference(&a).cloned().collect());
        return match (less.is_empty(), more.is_empty()) {
            (true, true) => "a warning's text or how many".into(),
            (false, _) => format!("no warning {}", less.join(", ")),
            _ => format!("extra warning {}", more.join(", ")),
        };
    }
    if first(&a, "  = ") != first(&b, "  = ") {
        return "columns' names or how many".into();
    }
    if first(&a, "  = ").is_none() {
        return "affected rows, id or info".into();
    }
    if a.len() != b.len() {
        return "HOW MANY ROWS".into();
    }
    let sorted = |v: &[String]| v.iter().cloned().collect::<BTreeSet<_>>();
    if sorted(&a) == sorted(&b) { "ORDER OF ROWS".into() } else { "VALUES".into() }
}

/// An answer without what roll mysql says otherwise on purpose: who `root` connects as, and what the
/// server calls itself.
fn plain(text: &str) -> String {
    ["root@localhost", "root@127.0.0.1", "root@%", "`root`@`localhost`", "`root`@`%`"]
        .iter()
        .fold(text.to_string(), |t, who| t.replace(who, "root"))
        .replace("MySQL Community Server - GPL", "roll mysql")
}

type Played = (String, PathBuf, Vec<Statement>, Vec<Reply>);

/// Every script's answers. Each server takes the next script when it is done with one; without
/// servers each script gets an engine of its own.
async fn played(urls: Option<&str>, numbers: Option<Numbers>) -> Vec<Played> {
    // The longest first, so that none is left to one server at the end.
    let mut all = scripts();
    all.sort_by_key(|(_, path)| std::fs::metadata(path).unwrap().len());
    let all = std::sync::Arc::new(std::sync::Mutex::new(all));
    let servers: Vec<Option<String>> = match urls {
        Some(urls) => urls.split(',').map(|url| Some(url.to_string())).collect(),
        None => vec![None; std::thread::available_parallelism().map_or(2, usize::from)],
    };
    let servers = servers.into_iter().map(|server| {
        let all = all.clone();
        tokio::spawn(async move {
            let mut out = Vec::new();
            loop {
                let Some((name, path)) = all.lock().unwrap().pop() else { return out };
                let statements = script::parse(&std::fs::read_to_string(&path).unwrap());
                let replies = match &server {
                    Some(url) => {
                        target::reset(url).await.expect("an empty server");
                        play(url, &statements, numbers).await
                    }
                    None => {
                        let ours = ours::Server::start().await;
                        play(&ours.url, &statements, numbers).await
                    }
                };
                out.push((name, path, statements, replies));
            }
        })
    });
    let servers: Vec<_> = servers.collect();
    let mut out: Vec<Played> = Vec::new();
    for s in servers {
        out.extend(s.await.expect("a server's scripts"));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// A wrong answer: `part` is `answer`, or `columns` when only their definitions differ.
struct Wrong {
    script: String,
    id: String,
    part: &'static str,
    sql: String,
    was: Reply,
    is: Reply,
}

impl Wrong {
    fn key(&self) -> String {
        format!("{} {} {}", self.script, self.id, self.part)
    }

    /// What to count it under: the engine's own error without its names, or what is different.
    fn cause(&self) -> String {
        match self.is.text.strip_prefix("  error ") {
            _ if self.part == "columns" => format!("column definitions: {}", columns_differ(&self.was.meta, &self.is.meta)),
            Some(e) => {
                let mut plain = false;
                let named = e.trim().split('\'').map(|p| {
                    plain = !plain;
                    if plain || p.len() < 20 && p.bytes().all(|b| b.is_ascii_uppercase() || b" _()".contains(&b)) { p } else { "…" }
                });
                named.collect::<Vec<_>>().join("'")
            }
            None if self.was.text.starts_with("  error ") => {
                format!("no error where MySQL has {}", self.was.text[8..].split(' ').next().unwrap())
            }
            None => format!("answer: {}", answers_differ(&self.was.text, &self.is.text)),
        }
    }
}

/// Plays every script at `ROLL_COMPAT_URL`.
#[tokio::test(flavor = "multi_thread")]
async fn answers_are_the_real_servers() {
    // (Unless somebody says otherwise it is checked, so that a gate can't be green with a difference that nobody looked at.)
    let mode = std::env::var("ROLL_COMPAT").unwrap_or_else(|_| "check".into());
    assert!(["record", "verify", "check", "accept", "params"].contains(&mode.as_str()), "ROLL_COMPAT={mode}");
    let url = std::env::var("ROLL_COMPAT_URL").ok();
    // (With an URL the real server would be compared with its own record, and always be right.)
    assert_eq!(url.is_some(), mode != "check" && mode != "accept", "ROLL_COMPAT_URL is the real server's, for record, verify and params; check and accept ask roll mysql in this process");
    if mode == "params" {
        return as_parameters(&url.expect("ROLL_COMPAT_URL: the real server")).await;
    }
    let (mut wrong, mut totals) = (Vec::new(), BTreeMap::new());
    for (name, path, statements, replies) in played(url.as_deref(), None).await {
        if mode == "record" {
            std::fs::write(path.with_extension("rec"), write_record(&statements, &replies)).unwrap();
            continue;
        }
        let record = recorded(&path, &statements).unwrap_or_else(|why| panic!("{name}: {why}"));
        totals.insert(name.clone(), statements.len());
        for ((s, was), is) in statements.into_iter().zip(record).zip(replies).filter(|((_, was), is)| was != is) {
            let same = was.text == is.text || mode != "verify" && plain(&was.text) == plain(&is.text);
            // (Users are made in roll, not in SQL, and an error says so.)
            if same && was.meta == is.meta || is.text.contains("users of this database are managed in roll") {
                continue;
            }
            let part = if same { "columns" } else { "answer" };
            wrong.push(Wrong { script: name.clone(), id: s.id, part, sql: s.sql, was, is });
        }
    }
    let shown = |w: &Wrong| {
        format!("{}: {}\n  ({})\nMySQL\n{}{}here\n{}{}", w.key(), w.sql, w.cause(), w.was.meta, w.was.text, w.is.meta, w.is.text)
    };
    // (Everything that differs, also what is pending.)
    let all = Path::new(env!("CARGO_TARGET_TMPDIR")).join("compat.diff");
    std::fs::write(&all, wrong.iter().map(|w| shown(w) + "\n").collect::<String>()).unwrap();
    println!("differences: {}", all.display());
    let pending = std::fs::read_to_string(root().join("pending.txt")).unwrap_or_default();
    let pending: BTreeSet<&str> = if mode == "verify" { BTreeSet::new() } else { pending.lines().collect() };
    if mode == "accept" {
        let keys: BTreeSet<String> = wrong.iter().map(Wrong::key).collect();
        let kept = pending.iter().filter(|k| !totals.contains_key(k.split(' ').next().unwrap())).map(|k| k.to_string());
        let all: BTreeSet<String> = keys.into_iter().chain(kept).collect();
        std::fs::write(root().join("pending.txt"), all.iter().map(|k| format!("{k}\n")).collect::<String>()).unwrap();
        if std::env::var("ROLL_COMPAT_ONLY").is_err() {
            std::fs::write(root().join("STATUS.md"), status(&wrong, &totals)).unwrap();
        }
        return;
    }
    let new: Vec<String> = wrong
        .iter()
        .filter(|w| !pending.contains(w.key().as_str()))
        .map(shown)
        .collect();
    let keys: BTreeSet<String> = wrong.iter().map(Wrong::key).collect();
    let right: Vec<&&str> =
        pending.iter().filter(|k| totals.contains_key(k.split(' ').next().unwrap()) && !keys.contains(**k)).collect();
    println!("{} of {} answers wrong, {} not in pending.txt", wrong.len(), totals.values().sum::<usize>(), new.len());
    assert!(new.is_empty(), "{}", new.join("\n"));
    assert!(right.is_empty(), "right now, take them out of pending.txt (ROLL_COMPAT=accept): {right:?}");
}

/// Changes and queries whose constants are sent (`sent_changes.txt`): what is made of a sent one isn't in a script's record. `ROLL_COMPAT=record` asks MySQL and
/// writes the file anew.
#[tokio::test(flavor = "multi_thread")]
async fn sent_changes_take_the_real_servers_rows() {
    let read = |name: &str| std::fs::read_to_string(root().join(name)).unwrap();
    let (tables, text) = (read("sent_changes.sql"), read("sent_changes.txt"));
    let changes: Vec<Vec<String>> = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.splitn(3, " | ").map(str::to_string).collect()).collect();
    let real = std::env::var("ROLL_COMPAT_URL").ok().filter(|_| std::env::var("ROLL_COMPAT").is_ok_and(|m| m == "record"));
    let each = changes.len().div_ceil(if real.is_some() { 1 } else { 4 });
    let parts: Vec<_> = changes.chunks(each).map(|part| tokio::spawn(took(real.clone(), tables.clone(), part.to_vec()))).collect();
    let mut said = Vec::new();
    for p in parts {
        said.extend(p.await.unwrap());
    }
    assert_eq!(said.len(), changes.len());
    if real.is_some() {
        let head = text.lines().filter(|l| l.starts_with('#')).map(|l| format!("{l}\n"));
        let lines = changes.iter().zip(&said).map(|(c, said)| format!("{} | {said} | {}\n", c[0], c[2]));
        return std::fs::write(root().join("sent_changes.txt"), head.chain(lines).collect::<String>()).unwrap();
    }
    let wrong: Vec<String> = changes.iter().zip(&said).filter(|(c, said)| (c[1] == **said) == c[0].ends_with(", cut")).map(|(c, said)| format!("{}: {}\n  MySQL {}\n  here  {said}", c[0], c[2], c[1])).collect();
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), changes.len(), wrong.join("\n"));
}

/// How many rows each of these changes takes, or what a query answers, on a server of its own or the one at `real`.
async fn took(real: Option<String>, tables: String, changes: Vec<Vec<String>>) -> Vec<String> {
    let ours = if real.is_none() { Some(ours::Server::start().await) } else { None };
    let url = real.clone().unwrap_or_else(|| ours.as_ref().unwrap().url.clone());
    if real.is_some() {
        target::reset(&url).await.expect("an empty server");
    }
    let made = play(&url, &script::parse(&tables), None).await;
    assert!(made.iter().all(|r| !r.text.contains("error")), "{}", made.iter().map(|r| r.text.as_str()).collect::<String>());
    let mut out = Vec::new();
    for c in &changes {
        let numbers = match c[0].trim_end_matches(", cut") {
            "written" => None,
            "numbers" => Some(Numbers::Typed),
            "texts" => Some(Numbers::Texts),
            how => panic!("{how}"),
        };
        // (MySQL counts a DELETE's rows down, and not up again on ROLLBACK: it would plan the next for fewer.)
        let sql = format!("START TRANSACTION;\n{};\nROLLBACK;\nANALYZE TABLE t;\n", c[2]);
        let said = play(&url, &script::parse(&sql), numbers).await;
        let mut lines = said[1].text.lines();
        let its = match lines.next().unwrap_or_default() {
            names if names.starts_with("  = ") => lines.take_while(|l| !l.starts_with("  rows ")).map(|l| l.trim().replace(" | ", ", ")).collect::<Vec<_>>().join("; "),
            done => done.split("  Warnings").next().unwrap().to_string(),
        };
        out.push(its.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    out
}

/// The scripts again, prepared and with parameters, on both servers: nothing is recorded, what differs is printed.
async fn as_parameters(url: &str) {
    let numbers = std::env::var("ROLL_COMPAT_NUMBERS").unwrap_or("typed".into());
    let numbers = Numbers::named(&numbers).unwrap_or_else(|| panic!("ROLL_COMPAT_NUMBERS={numbers}"));
    let (real, ours) = (played(Some(url), Some(numbers)).await, played(None, Some(numbers)).await);
    let pending = std::fs::read_to_string(root().join("pending.txt")).unwrap_or_default();
    let (mut asked, mut known, mut more, mut causes) = (0, 0, 0, BTreeMap::<String, Vec<String>>::new());
    for ((name, _, statements, was), (_, _, _, is)) in real.into_iter().zip(ours) {
        for ((s, was), is) in statements.into_iter().zip(was).zip(is) {
            if !was.text.contains("  prepared: ") && !is.text.contains("  prepared: ") {
                continue;
            }
            asked += 1;
            // (What MySQL refuses as a parameter and roll takes isn't wrong, but the script goes on otherwise.)
            let refused = |r: &Reply| r.text.contains("  not prepared: ") || r.text.contains("Incorrect arguments to mysqld_stmt_execute");
            if refused(&was) && !refused(&is) {
                more += 1;
                break;
            }
            if loose(&plain(&was.text)) == loose(&plain(&is.text)) {
                continue;
            }
            // (Wrong without parameters too.)
            if pending.contains(&format!("{name} {} answer", s.id)) {
                known += 1;
                continue;
            }
            let w = Wrong { script: name.clone(), id: s.id, part: "answer", sql: s.sql, was, is };
            causes.entry(w.cause()).or_default().push(format!("{}: {}\nMySQL\n{}here\n{}", w.script, w.sql, w.was.text, w.is.text));
        }
    }
    let mut causes: Vec<_> = causes.into_iter().collect();
    causes.sort_by_key(|(_, of)| std::cmp::Reverse(of.len()));
    let wrong: usize = causes.iter().map(|(_, of)| of.len()).sum();
    println!("{asked} statements with parameters ({numbers:?}), {wrong} differ, {known} more as without parameters; {more} scripts left where only MySQL refuses one");
    for (cause, of) in causes {
        println!("== {} x {cause}\n{}", of.len(), of.join("\n"));
    }
}

/// Without how many decimals a number has, and an error's words.
fn loose(text: &str) -> String {
    let number = |word: &str| match word.split_once('.') {
        Some((_, after)) if !after.is_empty() && after.bytes().all(|b| b.is_ascii_digit()) => word.trim_end_matches('0').trim_end_matches('.').to_string(),
        _ => word.to_string(),
    };
    let line = |l: &str| match l.strip_prefix("  error ") {
        Some(e) => format!("  error {}", e.split(' ').next().unwrap()),
        None => l.split(' ').map(number).collect::<Vec<_>>().join(" "),
    };
    text.lines().filter(|l| !l.starts_with("  = ")).map(line).collect::<Vec<_>>().join("\n")
}

/// STATUS.md: what is wrong, by how many applications it stops.
fn status(wrong: &[Wrong], totals: &BTreeMap<String, usize>) -> String {
    let mut out = String::from(
        "# roll mysql beside MySQL 8.4.13\n\nWritten by `ROLL_COMPAT=accept` (tests/compat.rs); don't edit it.\n\n\
         ## What to do next\n\nWrong answers by cause, those that stop most applications (`sql/apps/`) first.\n\n\
         In capitals: rows that are wrong.\n\n\
         | applications | scripts | statements | cause | for example |\n| ---: | ---: | ---: | --- | --- |\n",
    );
    let mut causes: BTreeMap<String, Vec<&Wrong>> = BTreeMap::new();
    for w in wrong {
        causes.entry(w.cause()).or_default().push(w);
    }
    let scripts = |of: &[&Wrong], apps: bool| {
        of.iter().filter(|w| !apps || w.script.starts_with("apps/")).map(|w| &w.script).collect::<BTreeSet<_>>().len()
    };
    let mut causes: Vec<_> = causes.into_iter().map(|(c, of)| (scripts(&of, true), scripts(&of, false), of.len(), c, of[0])).collect();
    causes.sort_by_key(|c| std::cmp::Reverse((c.0, c.1, c.2)));
    for (apps, all, n, cause, first) in causes {
        let sql: String = first.sql.split_whitespace().collect::<Vec<_>>().join(" ").replace('|', "\\|").chars().take(110).collect();
        let _ = writeln!(out, "| {apps} | {all} | {n} | {} | {}: `{sql}` |", cause.replace('|', "\\|").replace('\n', ""), first.script);
    }
    let sum = |apps: bool| {
        let of: usize = totals.iter().filter(|(n, _)| n.starts_with("apps/") == apps).map(|(_, t)| t).sum();
        let bad = |part| wrong.iter().filter(|w| w.script.starts_with("apps/") == apps && w.part == part).count();
        format!("{} of {of} answers right ({} of them with other column definitions)", of - bad("answer"), bad("columns"))
    };
    let _ = write!(out, "\n## Scripts\n\nApplications: {}. Areas: {}.\n", sum(true), sum(false));
    // What has to be right before roll mysql is switched on, each with the scripts that ask it.
    out.push_str("\n## Before it is switched on\n\nWhat applications meet first comes first (`before_on.txt`).\n\n| still wrong | of | what | asked by |\n| ---: | ---: | --- | --- |\n");
    for (scripts, what) in before_on() {
        let of = |n: &str| scripts.iter().any(|s| s == n);
        let left = wrong.iter().filter(|w| w.part == "answer" && of(&w.script)).count();
        let asked: usize = totals.iter().filter(|(n, _)| of(n)).map(|(_, t)| t).sum();
        let _ = writeln!(out, "| {left} | {asked} | {what} | {} |", scripts.join(", "));
    }
    // What was written down by hand: the applications' wrong answers one by one, `apps/run.sh check` and
    // `drivers/run.sh` against mysql-server, `random.rs` at length.
    for (file, title) in [
        ("kinds.txt", "What the applications' wrong answers are"),
        ("live.txt", "The programs themselves, on roll mysql"),
        ("random.txt", "Random queries"),
    ] {
        if let Ok(text) = std::fs::read_to_string(root().join(file)) {
            let _ = write!(out, "\n### {title}\n\n```text\n{text}```\n");
        }
    }
    out.push_str("\n| script | right | of | wrong columns only |\n| --- | ---: | ---: | ---: |\n");
    for (name, total) in totals {
        let of = |part| wrong.iter().filter(|w| w.script == *name && w.part == part).count();
        let _ = writeln!(out, "| {name} | {} | {total} | {} |", total - of("answer"), of("columns"));
    }
    out
}
