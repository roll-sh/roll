//! What DDL does beside other sessions' DDL, step by step, as PostgreSQL 18.6 does it: a table
//! renamed, replaced, dropped or given away while a command waits for its lock (`names.txt`),
//! commands of users without rights, and of owners who lose the table meanwhile (`rights.txt`),
//! the locks each command holds (`locks.txt`), drops' cascades (`drops.txt`),
//! foreign keys' actions (`actions.txt`), DDL that a command's functions run (`nested.txt`),
//! what statements of every kind do once they have the locks they waited for (`bound.txt`), and
//! as whom SECURITY DEFINER functions do it (`definer.txt`).
//! The files, in `ddl_scenarios/`, each with its
//! transcript recorded from 18.6 (`.out`):
//!
//!     S: <sql>          before the first scenario: what every one starts from
//!     F: <query>        likewise: run at the end of each, by a session of its own
//!     == <name>
//!     s1: <sql>         a step of session s1 (`s1@role`: as that role)
//!     s1: +<sql>        likewise, waited for until it ends (a lock_timeout's)
//!     s1: <copy> <- <line>    COPY FROM STDIN and its data (\n between its lines)
//!     LK                the locks the sessions hold on what was there before
//!     F: <query>        one more at the end
//!
//! A step says what it returned, or that it waits; then what the sessions waiting before it did.
//! Which locks a session holds is given by the modes they block, together: "t: AccessExclusive"
//! also for one holding ShareLock on t besides. Record them again from a reference:
//!
//!     DDL_SCENARIOS_REF=127.0.0.1:55499 cargo test -p pg-engine --test ddl_scenarios
//!
//! (one with max_prepared_transactions; user postgres, password from DDL_SCENARIOS_PASSWORD or `pw`; it makes and drops databases
//! `ddl_scenarios*` and the roles `rvo` and `rvp` there).

mod common;

use common::Event;
use common::pgclient::PgClient;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Default)]
struct File {
    setup: Vec<String>,
    finals: Vec<String>,
    scenarios: Vec<(String, Vec<String>)>,
}

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/ddl_scenarios").join(name)
}

fn parse(name: &str) -> File {
    let mut f = File::default();
    for l in std::fs::read_to_string(path(name)).unwrap().lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(n) = l.strip_prefix("== ") {
            f.scenarios.push((n.to_string(), Vec::new()));
        } else if let Some((_, steps)) = f.scenarios.last_mut() {
            steps.push(l.to_string());
        } else if let Some(q) = l.strip_prefix("S: ") {
            f.setup.push(q.to_string());
        } else {
            f.finals.push(l.strip_prefix("F: ").expect("S: or F: before the first scenario").to_string());
        }
    }
    f
}

/// The server the scenarios run on.
struct Server {
    addr: String,
    password: String,
}

impl Server {
    fn connect(&self, db: &str) -> PgClient {
        PgClient::connect(&self.addr, "postgres", &self.password, db).unwrap_or_else(|e| panic!("connect to {db}: {e:?}"))
    }
}

/// Results as one line: the rows, or the error's code and message.
fn line(events: &[Event]) -> String {
    let mut out = Vec::new();
    for e in events {
        match e {
            Event::Error(f) => out.push(format!("ERR {} {}", f.code, no_oids(&f.message))),
            Event::Result { rows, .. } => {
                out.extend(rows.iter().map(|r| no_oids(&r.iter().map(|v| v.as_deref().unwrap_or("NULL")).collect::<Vec<_>>().join("|"))));
            }
            Event::Notice(_) => {}
        }
    }
    if out.is_empty() { "ok".into() } else { out.join(" ; ") }
}

/// `s` on one line, its numbers of five digits and more hidden: oids.
fn no_oids(s: &str) -> String {
    let (mut t, mut digits) = (String::new(), String::new());
    for c in s.chars().map(Some).chain([None]) {
        match c {
            Some(c) if c.is_ascii_digit() => digits.push(c),
            c => {
                t += if digits.len() > 4 { "N" } else { &digits };
                digits.clear();
                t.extend(c.map(|c| if c == '\n' { ' ' } else { c }));
            }
        }
    }
    t
}

fn run(c: &mut PgClient, sql: &str) {
    let r = line(&c.simple_query(sql).unwrap());
    assert!(!r.contains("ERR "), "{sql}: {r}");
}

const MODES: [(&str, u8); 8] = [
    // (Which modes each conflicts with, by bit: AccessShare is 0.)
    ("AccessShare", 0b1000_0000),
    ("RowShare", 0b1100_0000),
    ("RowExclusive", 0b1111_0000),
    ("ShareUpdateExclusive", 0b1111_1000),
    ("Share", 0b1110_1100),
    ("ShareRowExclusive", 0b1111_1100),
    ("Exclusive", 0b1111_1110),
    ("AccessExclusive", 0b1111_1111),
];

/// The relation locks the sessions hold, each relation's as the fewest modes that block as much.
fn held(ctl: &mut PgClient, pids: &BTreeMap<String, String>) -> String {
    let sql = "SELECT l.pid, l.relation::regclass::text, l.mode FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
               WHERE l.locktype = 'relation' AND l.granted AND l.relation >= 16384 AND c.relnamespace <> 'pg_toast'::regnamespace \
               AND NOT (c.relkind IN ('i', 'I') AND l.mode = 'AccessShareLock') \
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let mut blocks: BTreeMap<(String, String), u8> = BTreeMap::new();
    for e in ctl.simple_query(sql).unwrap() {
        if let Event::Result { rows, .. } = e {
            for r in rows {
                let [pid, rel, mode] = [0, 1, 2].map(|i| r[i].clone().unwrap_or_default());
                let Some(s) = pids.iter().find(|p| *p.1 == pid).map(|p| p.0.clone()) else { continue };
                let m = MODES.iter().find(|m| m.0 == mode.trim_end_matches("Lock")).expect("a lock mode").1;
                *blocks.entry((s, rel)).or_default() |= m;
            }
        }
    }
    let name = |b: u8| match MODES.iter().find(|m| m.1 == b) {
        Some(m) => m.0.to_string(),
        None => MODES.iter().rev().filter(|m| m.1 & !b == 0).map(|m| m.0).take(2).collect::<Vec<_>>().join("+"),
    };
    let all: Vec<String> = blocks.iter().map(|((s, rel), b)| format!("{s} {rel}: {}", name(*b))).collect();
    if all.is_empty() { "none".into() } else { all.join(", ") }
}

fn transcript(srv: &Server, ctl: &mut PgClient, db: &str, finals: &[String], steps: &[String]) -> String {
    run(ctl, &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
    // (The connection that filled the template may still be closing: 55006.)
    let create = format!("CREATE DATABASE {db} TEMPLATE ddl_scenarios_template");
    while let r = line(&ctl.simple_query(&create).unwrap()) && r != "ok" {
        assert!(r.starts_with("ERR 55006"), "{create}: {r}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut inside = srv.connect(db);
    let mut sessions: BTreeMap<String, PgClient> = BTreeMap::new();
    let mut pids: BTreeMap<String, String> = BTreeMap::new();
    let mut waiting: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut last = Vec::new();
    for step in steps {
        if step == "LK" {
            writeln!(out, "LK {}", held(&mut inside, &pids)).unwrap();
            continue;
        }
        let (who, sql) = step.split_once(": ").expect("<session>: <sql>");
        if who == "F" {
            last.push(sql.to_string());
            continue;
        }
        let (s, role) = who.split_once('@').unwrap_or((who, ""));
        if !sessions.contains_key(s) {
            let mut c = srv.connect(db);
            pids.insert(s.into(), line_raw(&c.simple_query("SELECT pg_backend_pid()").unwrap()));
            if !role.is_empty() {
                run(&mut c, &format!("SET SESSION AUTHORIZATION {role}"));
            }
            sessions.insert(s.into(), c);
        }
        assert!(!waiting.iter().any(|w| w == s), "{step}: {s} still waits");
        writeln!(out, "{who}: {sql}").unwrap();
        // (Waited for to its end, a lock_timeout's.)
        if let Some(sql) = sql.strip_prefix('+') {
            writeln!(out, "  {s} <- {}", line(&sessions.get_mut(s).unwrap().simple_query(sql).unwrap())).unwrap();
            continue;
        }
        // (COPY FROM STDIN <- its line.)
        let copy = sql.split_once(" <- ").map(|(copy, data)| format!("{copy}\n\\copy-data\n{}\n", data.replace("\\n", "\n")));
        sessions.get_mut(s).unwrap().send_query(copy.as_deref().unwrap_or(sql)).unwrap();
        waiting.push(s.into());
        // Every session has answered or is blocked, twice in a row (one that was woken may
        // block again).
        let mut said: Vec<String> = Vec::new();
        let limit = Instant::now() + Duration::from_secs(20);
        let mut settled = 0;
        while settled < 2 {
            assert!(Instant::now() < limit, "{step}: {waiting:?} neither done nor waiting\n{out}");
            settled += 1;
            waiting.retain(|w| {
                let c = sessions.get_mut(w).unwrap();
                if c.readable_within(Duration::from_millis(2)).unwrap() {
                    settled = 0;
                    // (A COPY has asked for its data, and may wait for a partition's lock with it.)
                    let copy = w == s && copy.is_some();
                    c.set_timeout(copy.then_some(Duration::from_millis(200))).unwrap();
                    let r = c.results();
                    c.set_timeout(None).unwrap();
                    let r = match r {
                        Err(_) if copy => return true,
                        r => r.unwrap(),
                    };
                    said.push(format!("  {w} <- {}", line(&r)));
                    return false;
                }
                let blocked = format!("SELECT cardinality(pg_blocking_pids({})) > 0", pids[w]);
                if line(&ctl.simple_query(&blocked).unwrap()) != "t" {
                    settled = 0;
                }
                true
            });
        }
        if waiting.iter().any(|w| w == s) {
            said.push(format!("  {s} waits"));
        }
        said.sort();
        said.iter().for_each(|l| writeln!(out, "{l}").unwrap());
    }
    for w in &waiting {
        writeln!(out, "  {w} STUCK").unwrap();
    }
    drop(sessions);
    for q in finals.iter().chain(&last) {
        writeln!(out, "F {}", line(&inside.simple_query(q).unwrap())).unwrap();
    }
    // (Some errors name the database.)
    out.replace(db, "the_db")
}

fn line_raw(events: &[Event]) -> String {
    match events {
        [Event::Result { rows, .. }, ..] => rows[0][0].clone().unwrap(),
        e => panic!("no row: {e:?}"),
    }
}

/// The transcripts as a file keeps them: a final query's answer whole the first time (`F1= ...`),
/// then by its number (`F1`), as most scenarios end alike.
fn packed(done: &[(String, String)]) -> String {
    let (mut out, mut seen) = (String::new(), BTreeMap::new());
    for (name, t) in done {
        writeln!(out, "== {name}").unwrap();
        for l in t.lines() {
            let Some(answer) = l.strip_prefix("F ") else {
                writeln!(out, "{l}").unwrap();
                continue;
            };
            let n = seen.len() + 1;
            match seen.get(answer) {
                Some(n) => writeln!(out, "F{n}").unwrap(),
                None => {
                    seen.insert(answer.to_string(), n);
                    writeln!(out, "F{n}= {answer}").unwrap();
                }
            }
        }
    }
    out
}

/// What `packed` packed.
fn unpacked(text: &str) -> BTreeMap<String, String> {
    let (mut all, mut seen) = (BTreeMap::new(), BTreeMap::new());
    let mut at: Option<&mut String> = None;
    for l in text.lines() {
        if let Some(name) = l.strip_prefix("== ") {
            at = Some(all.entry(name.to_string()).or_insert_with(String::new));
            continue;
        }
        let t = at.as_mut().expect("a scenario's name first");
        match l.strip_prefix('F').and_then(|r| r.split_once("= ").map(|(n, a)| (n, Some(a))).or(Some((r, None)))) {
            Some((n, answer)) if n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty() => {
                if let Some(a) = answer {
                    seen.insert(n, a);
                }
                writeln!(t, "F {}", seen[n]).unwrap();
            }
            _ => writeln!(t, "{l}").unwrap(),
        }
    }
    all
}

const FILES: [&str; 8] = ["locks", "names", "rights", "drops", "actions", "nested", "bound", "definer"];

/// Refused with 40001 where 18.6 goes on: a transaction that ran DDL keeps the catalog it began with,
/// and what another session did to the table's columns since can't be told from it (`catmerge`).
/// Until its catalog moves forward: one that is as 18.6's again comes off the list.
const REFUSED: [&str; 5] = [
    "dropcol | pinned | ALTER TABLE t ADD CHECK (a < 100)",
    "dropcol | pinned | CREATE RULE r2 AS ON UPDATE TO t DO ALSO NOTHING",
    "dropcol | pinned | ALTER POLICY po ON t USING (a > 1)",
    "rencol | pinned | ALTER TABLE t ALTER a SET DEFAULT 5",
    "addcol | pinned | UPDATE t SET a = 77",
];

/// Every scenario's transcript, by file.
fn transcripts(srv: &Server, threads: usize) -> Vec<(&'static str, Vec<(String, String)>)> {
    let mut ctl = srv.connect("postgres");
    let clean = |ctl: &mut PgClient| {
        for k in 0..threads {
            run(ctl, &format!("DROP DATABASE IF EXISTS ddl_scenarios_{k} WITH (FORCE)"));
        }
        run(ctl, "DROP DATABASE IF EXISTS ddl_scenarios_template WITH (FORCE)");
        run(ctl, "DROP ROLE IF EXISTS rvo, rvp");
    };
    clean(&mut ctl);
    run(&mut ctl, "CREATE ROLE rvo; CREATE ROLE rvp");
    let mut all = Vec::new();
    for name in FILES {
        let f = parse(&format!("{name}.txt"));
        run(&mut ctl, "DROP DATABASE IF EXISTS ddl_scenarios_template WITH (FORCE)");
        run(&mut ctl, "CREATE DATABASE ddl_scenarios_template");
        let mut t = srv.connect("ddl_scenarios_template");
        f.setup.iter().for_each(|sql| run(&mut t, sql));
        drop(t);
        let (next, done) = (AtomicUsize::new(0), Mutex::new(BTreeMap::new()));
        std::thread::scope(|s| {
            for k in 0..threads {
                let (f, next, done) = (&f, &next, &done);
                s.spawn(move || {
                    let mut ctl = srv.connect("postgres");
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some((_, steps)) = f.scenarios.get(i) else { break };
                        let t = transcript(srv, &mut ctl, &format!("ddl_scenarios_{k}"), &f.finals, steps);
                        done.lock().unwrap().insert(i, t);
                    }
                });
            }
        });
        let done = done.into_inner().unwrap();
        all.push((name, f.scenarios.iter().map(|s| s.0.clone()).zip(done.into_values()).collect()));
    }
    clean(&mut ctl);
    all
}

#[test]
fn ddl_beside_ddl_as_postgres_does() {
    if let Ok(addr) = std::env::var("DDL_SCENARIOS_REF") {
        let password = std::env::var("DDL_SCENARIOS_PASSWORD").unwrap_or_else(|_| "pw".into());
        for (name, done) in transcripts(&Server { addr, password }, 4) {
            std::fs::write(path(&format!("{name}.out")), packed(&done)).unwrap();
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        idle_close: Duration::from_millis(200),
        superuser: "postgres".into(),
        password: Some("pw".into()),
        // (Its ANALYZEs would take locks the scenarios wait for.)
        settings: vec![("autovacuum".into(), "off".into())],
        max_prepared_transactions: 10,
        ..Default::default()
    })
    .unwrap();
    let auth = pg_engine::server::AuthMethod::ScramSha256;
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap();
    let mut wrong = Vec::new();
    for (name, done) in transcripts(&Server { addr: addr.to_string(), password: "pw".into() }, 8) {
        let recorded = std::fs::read_to_string(path(&format!("{name}.out"))).unwrap();
        let mut recorded = unpacked(&recorded);
        for (n, here) in &done {
            let there = recorded.remove(n).unwrap_or("not recorded\n".into());
            let refused = REFUSED.contains(&n.as_str());
            if refused && there == *here {
                wrong.push(format!("{name}: {n}: as 18.6 now, take it off REFUSED\n"));
            }
            if there == *here || refused && here.contains("ERR 40001 ") {
                continue;
            }
            let (a, b): (Vec<&str>, Vec<&str>) = (there.lines().collect(), here.lines().collect());
            // (Likewise each statement of `bound`'s after its own DDL, which then writes nothing.)
            let own = n.ends_with(" | after its own DDL");
            let refused = |i: usize| own && (b.get(i).is_some_and(|l| l.contains("ERR 40001 ")) || a.get(i).is_some_and(|l| l.starts_with("F ")));
            let differs = |i: usize| a.get(i) != b.get(i) && !refused(i);
            let lines = (0..a.len().max(b.len())).filter(|&i| differs(i)).take(4);
            let shown: String = lines.map(|i| format!("  18.6: {}\n  here: {}\n", a.get(i).unwrap_or(&""), b.get(i).unwrap_or(&""))).collect();
            if own && shown.is_empty() {
                continue;
            }
            wrong.push(format!("{name}: {n}\n{shown}"));
        }
        assert!(recorded.is_empty(), "{name}.out has scenarios {name}.txt doesn't: {:?}", recorded.keys());
    }
    engine.shutdown();
    assert!(wrong.is_empty(), "{} scenarios differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// A transaction that ran DDL keeps the catalog it began with, so where 18.6 goes on with the
/// table that has the name now, its next DDL is refused. It never lands on the table that had the
/// name: ALTER TABLE added its column to that one.
#[test]
fn ddl_of_a_transaction_that_ran_ddl_leaves_the_table_that_had_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        ..Default::default()
    })
    .unwrap();
    let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let commands = [
        "ALTER TABLE t ADD c int",
        "ALTER TABLE t DROP a",
        "ALTER TABLE t ALTER a SET NOT NULL",
        "ALTER TABLE t ALTER a TYPE bigint",
        "ALTER TABLE t ADD CHECK (a < 100)",
        "ALTER TABLE t DROP CONSTRAINT ck",
        "ALTER TABLE t OWNER TO other",
        "ALTER TABLE t SET (fillfactor = 50)",
        "ALTER TABLE t ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE t DISABLE TRIGGER ALL",
        "ALTER TABLE t INHERIT p",
        "ALTER TABLE k ADD FOREIGN KEY (x) REFERENCES t",
        "ALTER TABLE t RENAME a TO z",
        "ALTER TABLE t SET SCHEMA s",
        "CREATE INDEX n ON t (a)",
        "CREATE POLICY po ON t",
        "CREATE STATISTICS st ON id, a FROM t",
        "REINDEX INDEX i",
        "TRUNCATE t",
        "DROP TABLE t",
        "GRANT SELECT ON t TO other",
        "CREATE PUBLICATION pb FOR TABLE t",
        "DROP TABLE IF EXISTS t",
        "ALTER TABLE IF EXISTS t ADD c int",
    ];
    for (n, command) in commands.into_iter().enumerate() {
        let run = |s: &mut pg_engine::session::Session, sql: &str| {
            for q in sql.split("; ") {
                s.query(q).unwrap_or_else(|e| panic!("{command}: {q}: {e:?}"));
            }
        };
        if n == 0 {
            run(&mut a, "CREATE ROLE other; CREATE SCHEMA s");
        }
        run(&mut a, "CREATE TABLE p (a int); CREATE TABLE k (x int)");
        for (t, i) in [("t", "i"), ("u", "j")] {
            run(&mut a, &format!("CREATE TABLE {t} (id int PRIMARY KEY, a int, CONSTRAINT ck CHECK (a > 0)); INSERT INTO {t} VALUES (1, 1); CREATE INDEX {i} ON {t} (a)"));
        }
        let state = "SELECT c.relname, c.relowner, c.relacl, c.relnamespace, c.reloptions, c.relrowsecurity, c.relfilenode, \
             (SELECT string_agg(attname || atttypid || attnotnull, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = c.oid), \
             (SELECT string_agg(conname, ',' ORDER BY conname) FROM pg_constraint WHERE conrelid = c.oid OR confrelid = c.oid), \
             (SELECT string_agg(polname, ',') FROM pg_policy WHERE polrelid = c.oid), (SELECT count(*) FROM pg_inherits WHERE inhrelid = c.oid), \
             (SELECT count(*) FROM pg_index WHERE indrelid = c.oid), (SELECT count(*) FROM pg_publication_rel WHERE prrelid = c.oid), (SELECT count(*) FROM pg_statistic_ext WHERE stxrelid = c.oid), \
             (SELECT count(*) FROM t_old) FROM pg_class c WHERE relname IN ('t_old', 'i_old') ORDER BY 1";
        run(&mut b, "BEGIN; CREATE TABLE own (i int)");
        run(&mut a, "ALTER TABLE t RENAME TO t_old; ALTER INDEX i RENAME TO i_old; ALTER TABLE u RENAME TO t; ALTER INDEX j RENAME TO i");
        let had = format!("{:?}", a.query(state).unwrap().last().unwrap().rows);
        // (Refused, or done to the table named t now.)
        let done = b.query(command);
        // (Nor passed over: a table has the name.)
        let skips = "SELECT count(*) FROM pg_class c JOIN pg_attribute a ON attrelid = c.oid WHERE relname = 't' AND attname = 'a'";
        let there = format!("{:?}", b.query(skips).map(|r| r.last().unwrap().rows.clone()));
        assert!(!command.contains("IF EXISTS") || done.is_err() || !there.contains("Int8(1)"), "{command}: {done:?}, {there}");
        b.query("COMMIT").unwrap_or_else(|e| panic!("{command}: {e:?}"));
        let has = format!("{:?}", a.query(state).unwrap().last().unwrap().rows);
        assert_eq!(has, had, "{command}");
        run(&mut a, "DROP TABLE IF EXISTS t, s.t, t_old, k, p, own CASCADE; DROP PUBLICATION IF EXISTS pb");
    }
    drop((a, b));
    engine.shutdown();
}

/// A statement whose locks let in a newer catalog is bound again, over and over only while it finds
/// relations to lock: beside sessions that commit DDL without a pause, each statement ends.
#[test]
fn statements_beside_ddl_without_a_pause_end() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        ..Default::default()
    })
    .unwrap();
    let (stop, commands) = (std::sync::atomic::AtomicBool::new(false), AtomicUsize::new(0));
    let (ended, wait) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        for k in 0..3 {
            let (engine, stop, commands) = (&engine, &stop, &commands);
            s.spawn(move || {
                let mut b = engine.connect(2 + k, "postgres", "postgres", "t").unwrap();
                while !stop.load(Ordering::Relaxed) {
                    b.query(&format!("CREATE TABLE made{k} (i int)")).unwrap();
                    b.query(&format!("DROP TABLE made{k}")).unwrap();
                    commands.fetch_add(2, Ordering::Relaxed);
                }
            });
        }
        s.spawn(|| {
            let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
            for q in [
                "CREATE TABLE t (id int, a int)",
                "CREATE TABLE pt (id int, a int) PARTITION BY LIST (id)",
                "CREATE TABLE p1 PARTITION OF pt FOR VALUES IN (1)",
                "CREATE TABLE p2 PARTITION OF pt FOR VALUES IN (2)",
                "PREPARE q AS SELECT count(*) FROM pt",
                "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS 'INSERT INTO pt VALUES (2, 1); UPDATE t SET a = 2'",
            ] {
                a.query(q).unwrap();
            }
            let statements = [
                "INSERT INTO t VALUES (1, 1)",
                "INSERT INTO pt VALUES (1, 1), (2, 2)",
                "UPDATE pt SET id = 3 - id",
                "EXECUTE q",
                "DO 'BEGIN INSERT INTO pt VALUES (1, 1); PERFORM count(*) FROM pt; END'",
                "SELECT f()",
                "MERGE INTO pt USING t ON pt.id = t.id + 9 WHEN NOT MATCHED THEN INSERT VALUES (1, 5)",
                "TRUNCATE t, pt",
            ];
            let done = (0..15).flat_map(|_| statements).try_for_each(|q| a.query(q).map(drop).map_err(|e| format!("{q}: {e:?}")));
            let _ = ended.send(done);
        });
        let done = wait.recv_timeout(Duration::from_secs(120));
        stop.store(true, Ordering::Relaxed);
        done.expect("a statement goes on for ever").unwrap();
    });
    assert!(commands.load(Ordering::Relaxed) > 50, "no DDL beside them");
    engine.shutdown();
}
