//! Waits a client can end: `statement_timeout`, `lock_timeout` (also `SET LOCAL` in a
//! transaction block) and a CancelRequest from another connection, over the simple and the
//! extended protocol (Parse / Bind / Execute; portals), for every kind of wait: row locks,
//! unique-key waits, relation locks, advisory locks, a SERIALIZABLE READ ONLY DEFERRABLE
//! transaction's wait for a safe snapshot, pg_sleep and a long scan.
//!
//! Each case leaves one transcript line (the waiter's error, and whether its connection and
//! the lock it waited for are usable afterwards); the lines expected are PostgreSQL 18.6's.
//! Re-record them by running the cases against a reference:
//!
//!     WIRE_WAITS_REF=127.0.0.1:55499 WIRE_WAITS_PASSWORD=pw \
//!       cargo test -p pg-engine --test wire_waits -- --ignored --nocapture
//!
//! (it makes and drops a database `wire_waits` there and prints the transcript; the reference needs
//! max_prepared_transactions).

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::server::{AuthMethod, ServerOptions};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls};

struct Target {
    host: String,
    port: u16,
    password: String,
    _engine: Option<(Arc<Engine>, tempfile::TempDir)>,
}

impl Target {
    fn engine() -> Target {
        let dir = tempfile::tempdir().unwrap();
        let opts = EngineOptions {
            data_dir: dir.path().to_path_buf(),
            cache_bytes: 4 << 20,
            memtable_bytes: 1 << 20,
            sync: false,
            idle_close: Duration::from_millis(100),
            superuser: "postgres".into(),
            password: Some("secret".into()),
            server_files: None,
            server_programs: false,
            shared_preload_libraries: Vec::new(),
            locale: Default::default(),
            outbound: Vec::new(),
            max_prepared_transactions: 2,
            auth_files: Default::default(),
            settings: Vec::new(),
        };
        let engine = Engine::open(opts).unwrap();
        let opts = ServerOptions { auth: AuthMethod::ScramSha256 };
        let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", opts).unwrap();
        Target {
            host: addr.ip().to_string(),
            port: addr.port(),
            password: "secret".into(),
            _engine: Some((engine, dir)),
        }
    }

    fn reference(addr: &str) -> Target {
        let (host, port) = addr.rsplit_once(':').expect("WIRE_WAITS_REF=host:port");
        Target {
            host: host.into(),
            port: port.parse().unwrap(),
            password: std::env::var("WIRE_WAITS_PASSWORD").unwrap_or_else(|_| "pw".into()),
            _engine: None,
        }
    }

    async fn connect(&self, db: &str) -> Client {
        let mut c = tokio_postgres::Config::new();
        c.host(&self.host)
            .port(self.port)
            .user("postgres")
            .password(&self.password)
            .dbname(db);
        let (client, conn) = c.connect(NoTls).await.expect("connect");
        tokio::spawn(conn);
        client
    }
}

const DB: &str = "wire_waits";

/// How the waiting statement is ended.
#[derive(Clone, Copy, Debug)]
enum End {
    /// `SET statement_timeout`.
    StatementTimeout,
    /// `SET lock_timeout` (a statement_timeout behind it ends waits that aren't for locks).
    LockTimeout,
    /// `BEGIN; SET LOCAL lock_timeout` (and statement_timeout), then the statement.
    LocalLockTimeout,
    /// A CancelRequest from another connection.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Proto {
    Simple,
    Extended,
}

/// A kind of wait: what the holder runs, the waiting statement (with `$n` parameters for the
/// extended protocol, the same values written in for the simple one), what ends the hold.
struct Wait {
    name: &'static str,
    hold: &'static str,
    /// Run by the waiter first (opening its transaction block when there is one).
    begin: &'static str,
    simple: &'static str,
    extended: &'static str,
    params: fn() -> Vec<Box<dyn ToSql + Sync + Send>>,
    release: &'static str,
}

fn waits() -> Vec<Wait> {
    vec![
        Wait {
            name: "row lock",
            hold: "BEGIN; SELECT v FROM t WHERE id = 1 FOR UPDATE",
            begin: "",
            simple: "UPDATE t SET v = v + 1 WHERE id = 1",
            extended: "UPDATE t SET v = v + 1 WHERE id = $1",
            params: || vec![Box::new(1i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "row lock (FOR SHARE)",
            hold: "BEGIN; UPDATE t SET v = v + 1 WHERE id = 2",
            begin: "",
            simple: "SELECT v FROM t WHERE id = 2 FOR SHARE",
            extended: "SELECT v FROM t WHERE id = $1 FOR SHARE",
            params: || vec![Box::new(2i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "unique key",
            hold: "BEGIN; INSERT INTO u VALUES (7)",
            begin: "",
            simple: "INSERT INTO u VALUES (7)",
            extended: "INSERT INTO u VALUES ($1)",
            params: || vec![Box::new(7i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "delete",
            hold: "BEGIN; SELECT v FROM t WHERE id = 6 FOR UPDATE",
            begin: "",
            simple: "DELETE FROM t WHERE id = 6",
            extended: "DELETE FROM t WHERE id = $1",
            params: || vec![Box::new(6i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "exclusion constraint",
            hold: "BEGIN; INSERT INTO ex VALUES ('[1,10)')",
            begin: "",
            simple: "INSERT INTO ex VALUES ('[5,15)')",
            extended: "INSERT INTO ex SELECT int4range($1, $2)",
            params: || vec![Box::new(5i32), Box::new(15i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "ON CONFLICT DO NOTHING",
            hold: "BEGIN; INSERT INTO u VALUES (8)",
            begin: "",
            simple: "INSERT INTO u VALUES (8) ON CONFLICT DO NOTHING",
            extended: "INSERT INTO u VALUES ($1) ON CONFLICT DO NOTHING",
            params: || vec![Box::new(8i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "ON CONFLICT DO UPDATE",
            hold: "BEGIN; INSERT INTO u VALUES (9)",
            begin: "",
            simple: "INSERT INTO u VALUES (9) ON CONFLICT (id) DO UPDATE SET id = excluded.id",
            extended: "INSERT INTO u VALUES ($1) ON CONFLICT (id) DO UPDATE SET id = excluded.id",
            params: || vec![Box::new(9i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "foreign key check",
            hold: "BEGIN; DELETE FROM parent WHERE id = 1",
            begin: "",
            simple: "INSERT INTO child VALUES (1)",
            extended: "INSERT INTO child VALUES ($1)",
            params: || vec![Box::new(1i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "relation lock",
            hold: "BEGIN; LOCK TABLE t IN ACCESS EXCLUSIVE MODE",
            begin: "",
            simple: "SELECT v FROM t WHERE id = 3",
            extended: "SELECT v FROM t WHERE id = $1",
            params: || vec![Box::new(3i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "advisory lock",
            hold: "SELECT pg_advisory_lock(42)",
            begin: "",
            simple: "SELECT pg_advisory_lock(42)",
            extended: "SELECT pg_advisory_lock($1)",
            params: || vec![Box::new(42i64)],
            release: "SELECT pg_advisory_unlock(42)",
        },
        Wait {
            name: "advisory xact lock",
            hold: "BEGIN; SELECT pg_advisory_xact_lock(43)",
            begin: "",
            simple: "SELECT pg_advisory_xact_lock_shared(43)",
            extended: "SELECT pg_advisory_xact_lock_shared($1)",
            params: || vec![Box::new(43i64)],
            release: "ROLLBACK",
        },
        Wait {
            name: "safe snapshot",
            hold: "BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM t; UPDATE t SET v = v WHERE id = 4",
            begin: "BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE",
            simple: "SELECT count(*) FROM t WHERE id > 0",
            extended: "SELECT count(*) FROM t WHERE id > $1",
            params: || vec![Box::new(0i32)],
            release: "ROLLBACK",
        },
        Wait {
            name: "pg_sleep",
            hold: "",
            begin: "",
            simple: "SELECT pg_sleep(30)",
            extended: "SELECT pg_sleep($1)",
            params: || vec![Box::new(30f64)],
            release: "",
        },
        Wait {
            name: "long scan",
            hold: "",
            begin: "",
            simple: "SELECT count(*) FROM generate_series(1, 100000) a, generate_series(1, 100000) b",
            extended: "SELECT count(*) FROM generate_series(1, $1) a, generate_series(1, $1) b",
            params: || vec![Box::new(100000i32)],
            release: "",
        },
    ]
}

/// A CONTEXT's tuple position (`while updating tuple (0,7) ...`) without its numbers: row
/// versions' positions are storage internals.
fn mask_tuple(w: &str) -> String {
    match w.split_once("tuple (").and_then(|(a, b)| Some((a, b.split_once(')')?.1))) {
        Some((a, rest)) => format!("{a}tuple (…){rest}"),
        None => w.to_string(),
    }
}

fn outcome<T>(r: Result<T, tokio_postgres::Error>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => match e.as_db_error() {
            Some(d) => {
                let mut s = format!("{} {}", d.code().code(), d.message());
                if let Some(w) = d.where_() {
                    s.push_str(&format!(" (CONTEXT: {})", mask_tuple(w)));
                }
                s
            }
            None => format!("client error: {e}"),
        },
    }
}

async fn run_waiter(c: &Client, w: &Wait, proto: Proto) -> String {
    match proto {
        Proto::Simple => outcome(c.simple_query(w.simple).await),
        Proto::Extended => {
            let params = (w.params)();
            let refs: Vec<&(dyn ToSql + Sync)> =
                params.iter().map(|p| p.as_ref() as &(dyn ToSql + Sync)).collect();
            outcome(c.query(w.extended, &refs).await)
        }
    }
}

fn cancel_later(c: &Client) -> tokio::task::JoinHandle<()> {
    let token = c.cancel_token();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        token.cancel_query(NoTls).await.unwrap();
    })
}

async fn case(t: &Target, w: &Wait, end: End, proto: Proto) -> String {
    let holder = t.connect(DB).await;
    let waiter = t.connect(DB).await;
    if !w.hold.is_empty() {
        holder.batch_execute(w.hold).await.unwrap();
    }
    let begin = match (w.begin, end) {
        ("", End::LocalLockTimeout) => "BEGIN",
        (b, _) => b,
    };
    let prep = match end {
        End::StatementTimeout => format!("SET statement_timeout = 300; {begin}"),
        End::LockTimeout => format!("SET lock_timeout = 300; SET statement_timeout = 1500; {begin}"),
        End::LocalLockTimeout => {
            format!("{begin}; SET LOCAL lock_timeout = 300; SET LOCAL statement_timeout = 1500")
        }
        End::Cancel => begin.to_string(),
    };
    if !prep.trim().is_empty() {
        waiter.batch_execute(&prep).await.unwrap();
    }
    let canceller = matches!(end, End::Cancel).then(|| cancel_later(&waiter));
    let start = Instant::now();
    let got = run_waiter(&waiter, w, proto).await;
    let took = start.elapsed();
    if let Some(c) = canceller {
        c.await.unwrap();
    }
    let mut line = format!("{} / {end:?} / {proto:?}: {got}", w.name);
    if took > Duration::from_secs(10) {
        line.push_str(" [took over 10 s]");
    }
    line.push_str(&format!("; then {}", outcome(waiter.simple_query("SELECT 1").await)));
    if !begin.is_empty() {
        waiter.batch_execute("ROLLBACK").await.unwrap();
    }
    waiter.batch_execute("RESET ALL").await.unwrap();
    // The hold ends; the statement that waited runs at once (it left the wait queue).
    if !w.release.is_empty() {
        holder.batch_execute(w.release).await.unwrap();
    }
    if !w.hold.is_empty() {
        waiter.batch_execute("SET statement_timeout = 5000").await.unwrap();
        if !w.begin.is_empty() {
            waiter.batch_execute(w.begin).await.unwrap();
        }
        let again = run_waiter(&waiter, w, Proto::Simple).await;
        line.push_str(&format!("; after the hold: {again}"));
        waiter.batch_execute("ROLLBACK; RESET ALL").await.unwrap();
        // Leave the tables as they were.
        waiter
            .batch_execute(
                "DELETE FROM u; DELETE FROM ex; DELETE FROM child; SELECT pg_advisory_unlock_all();
                 INSERT INTO t VALUES (6, 0) ON CONFLICT DO NOTHING",
            )
            .await
            .unwrap();
    }
    line
}

/// The portal case: Execute fetches rows of a FOR UPDATE portal one at a time, and the second
/// one waits for a row the holder locked.
async fn portal_case(t: &Target, end: End) -> String {
    let holder = t.connect(DB).await;
    let mut waiter = t.connect(DB).await;
    holder.batch_execute("BEGIN; SELECT v FROM t WHERE id = 2 FOR UPDATE").await.unwrap();
    match end {
        End::StatementTimeout => waiter.batch_execute("SET statement_timeout = 300").await.unwrap(),
        End::LockTimeout | End::LocalLockTimeout => {
            waiter.batch_execute("SET lock_timeout = 300").await.unwrap()
        }
        End::Cancel => {}
    }
    let canceller = matches!(end, End::Cancel).then(|| cancel_later(&waiter));
    let tx = waiter.transaction().await.unwrap();
    let portal = tx.bind("SELECT id FROM t ORDER BY id FOR UPDATE", &[]).await.unwrap();
    let first = match tx.query_portal(&portal, 1).await {
        Ok(rows) => format!("{} row", rows.len()),
        Err(e) => outcome::<()>(Err(e)),
    };
    let second = outcome(tx.query_portal(&portal, 1).await);
    if let Some(c) = canceller {
        c.await.unwrap();
    }
    drop(tx);
    let after = outcome(waiter.simple_query("SELECT 1").await);
    holder.batch_execute("ROLLBACK").await.unwrap();
    format!("portal / {end:?}: first Execute {first}; second {second}; then {after}")
}

/// The session timeouts that end a connection with a FATAL (idle_in_transaction_session_
/// timeout, transaction_timeout, idle_session_timeout), and how they meet statement_timeout.
/// Each case: the steps' outcomes, then how the connection ended (its task's error).
async fn session_timeout_cases(t: &Target) -> Vec<String> {
    let cases: [(&str, &[&str], u64); 12] = [
        ("idle_in_transaction in a block", &["SET idle_in_transaction_session_timeout = 300", "BEGIN", "SELECT 1"], 800),
        ("idle_in_transaction outside a block", &["SET idle_in_transaction_session_timeout = 300", "SELECT 1"], 800),
        ("idle_in_transaction in a failed block", &["SET idle_in_transaction_session_timeout = 300", "BEGIN", "SELECT 1/0"], 800),
        ("transaction_timeout idle in a block", &["SET transaction_timeout = 300", "BEGIN", "SELECT 1"], 800),
        ("transaction_timeout while running", &["SET transaction_timeout = 300", "SELECT pg_sleep(3)"], 0),
        ("transaction_timeout while running, extended", &["SET transaction_timeout = 300", "$SELECT pg_sleep(3)"], 0),
        ("transaction_timeout in a lock wait", &["SET transaction_timeout = 300", "UPDATE t SET v = v WHERE id = 5"], 0),
        ("transaction_timeout = statement_timeout", &["SET transaction_timeout = 300", "SET statement_timeout = 300", "SELECT pg_sleep(3)"], 0),
        ("statement_timeout < transaction_timeout", &["SET transaction_timeout = 1000", "SET statement_timeout = 200", "SELECT pg_sleep(3)", "SELECT 2"], 0),
        ("transaction_timeout set in a block", &["BEGIN", "SET transaction_timeout = 300", "SELECT 1"], 800),
        ("idle_session outside a block", &["SET idle_session_timeout = 300", "SELECT 1"], 800),
        ("idle_session in a block", &["SET idle_session_timeout = 300", "BEGIN", "SELECT 1"], 800),
    ];
    let mut out = Vec::new();
    for (name, steps, idle) in cases {
        let holder = t.connect(DB).await;
        holder.batch_execute("BEGIN; SELECT v FROM t WHERE id = 5 FOR UPDATE").await.unwrap();
        let (c, ended) = connect_watched(t).await;
        let mut got = Vec::new();
        for s in steps {
            let r = match s.strip_prefix('$') {
                Some(q) => outcome(c.query(q, &[]).await),
                None => outcome(c.simple_query(s).await),
            };
            got.push(r);
        }
        tokio::time::sleep(Duration::from_millis(idle)).await;
        let next = outcome(c.simple_query("SELECT 2").await);
        drop(c);
        let end = match tokio::time::timeout(Duration::from_secs(5), ended).await {
            Ok(Ok(Ok(()))) => "closed cleanly".to_string(),
            Ok(Ok(Err(e))) => match e.as_db_error() {
                Some(d) => format!("{} {} {}", d.severity(), d.code().code(), d.message()),
                None => format!("client error: {e}"),
            },
            _ => "still open".to_string(),
        };
        holder.batch_execute("ROLLBACK").await.unwrap();
        // ("connection closed" is the client's word for a query on a closed connection.)
        let next = if next.starts_with("client error") { "connection closed".into() } else { next };
        out.push(format!("{name}: {}; then {next}; connection: {end}", got.join(", ")));
    }
    out
}

/// lock_timeout and transaction_timeout changed while a statement or a transaction runs: a lock wait has the value there is
/// then (55P03; 57014, the statement_timeout behind it, where there is none), and transaction_timeout's clock starts and
/// stops as assign_transaction_timeout has it. `~n` is n idle milliseconds. All at the same time, each its own session.
async fn changed_limit_cases(t: &Target) -> Vec<String> {
    let cases: &[(&str, &[&str])] = &[
        ("SET LOCAL in a DO block", &["DO $$ BEGIN SET LOCAL lock_timeout = 200; PERFORM pg_advisory_lock(7); END $$"]),
        ("SET LOCAL in a DO block, a row", &["DO $$ BEGIN SET LOCAL lock_timeout = 200; UPDATE t SET v = 1 WHERE id = 5; END $$"]),
        // (A table of its own: on t it could queue before the case above, which would then wait for the table, not for the row,
        // and rightly name none. 18.6 does the same.)
        ("SET LOCAL in a DO block, DDL", &["DO $$ BEGIN SET LOCAL lock_timeout = 200; ALTER TABLE t2 ADD z int; END $$"]),
        ("set_config in the select list", &["SELECT set_config('lock_timeout', '200', false), pg_advisory_lock(7)"]),
        ("a function's SET clause", &["SELECT limited('pg_advisory_lock(7)')"]),
        ("a function's SET clause is over", &["DO $$ BEGIN PERFORM limited('1'); PERFORM pg_advisory_lock(7); END $$"]),
        ("lifted in a DO block", &["SET lock_timeout = 200", "DO $$ BEGIN SET LOCAL lock_timeout = 0; PERFORM pg_advisory_lock(7); END $$"]),
        ("RESET in a DO block", &["SET lock_timeout = 200", "DO $$ BEGIN RESET lock_timeout; PERFORM pg_advisory_lock(7); END $$"]),
        ("RESET ALL in a block", &["SET lock_timeout = 200", "BEGIN", "RESET ALL", "SET statement_timeout = 1500", "SELECT pg_advisory_lock(7)"]),
        ("undone by an exception", &["DO $$ BEGIN BEGIN SET LOCAL lock_timeout = 200; RAISE division_by_zero; EXCEPTION WHEN division_by_zero THEN END; PERFORM pg_advisory_lock(7); END $$"]),
        ("its lifting undone by an exception", &["DO $$ BEGIN SET LOCAL lock_timeout = 200; BEGIN SET LOCAL lock_timeout = 0; RAISE division_by_zero; EXCEPTION WHEN division_by_zero THEN END; PERFORM pg_advisory_lock(7); END $$"]),
        ("SET, then COMMIT in a DO block", &["DO $$ BEGIN SET lock_timeout = 200; COMMIT; PERFORM pg_advisory_lock(7); END $$"]),
        ("SET LOCAL, then COMMIT in a DO block", &["DO $$ BEGIN SET LOCAL lock_timeout = 200; COMMIT; PERFORM pg_advisory_lock(7); END $$"]),
        ("transaction_timeout in a DO block", &["DO $$ BEGIN SET LOCAL transaction_timeout = 300; PERFORM pg_sleep(1); END $$"]),
        ("transaction_timeout lifted in a DO block", &["SET transaction_timeout = 300", "DO $$ BEGIN SET LOCAL transaction_timeout = 0; PERFORM pg_sleep(0.7); END $$"]),
        ("transaction_timeout SET LOCAL, then COMMIT", &["DO $$ BEGIN SET LOCAL transaction_timeout = 300; COMMIT; PERFORM pg_sleep(0.7); END $$"]),
        ("transaction_timeout SET, then COMMIT", &["DO $$ BEGIN SET transaction_timeout = 300; COMMIT; PERFORM pg_sleep(1); END $$"]),
        ("transaction_timeout set in a block, idle at once", &["BEGIN", "SET transaction_timeout = 300", "~800"]),
        ("transaction_timeout raised in a block", &["SET transaction_timeout = 500", "BEGIN", "SET transaction_timeout = 5000", "SELECT pg_sleep(1)"]),
        ("transaction_timeout lowered in a block", &["SET transaction_timeout = 5000", "BEGIN", "SET transaction_timeout = 300", "SELECT pg_sleep(0.7)"]),
        ("transaction_timeout undone with a savepoint", &["BEGIN", "SAVEPOINT s", "SET transaction_timeout = 300", "ROLLBACK TO s", "SELECT pg_sleep(0.7)"]),
        ("transaction_timeout undone with a savepoint, set again", &["BEGIN", "SAVEPOINT s", "SET transaction_timeout = 700", "ROLLBACK TO s", "SET transaction_timeout = 5000", "SELECT pg_sleep(1.2)"]),
        ("transaction_timeout's lifting undone with a savepoint", &["SET transaction_timeout = 500", "BEGIN", "SAVEPOINT s", "SET transaction_timeout = 0", "ROLLBACK TO s", "SELECT pg_sleep(1)"]),
        ("transaction_timeout after an error", &["SET transaction_timeout = 500", "BEGIN", "SAVEPOINT s", "SELECT 1/0", "~800", "ROLLBACK TO s"]),
        ("transaction_timeout in a function's SET clause", &["SET transaction_timeout = 5000", "BEGIN", "SET transaction_timeout = 0", "SELECT ended('pg_sleep(1)')"]),
        ("transaction_timeout in a function's SET clause, over", &["DO $$ BEGIN PERFORM ended('1'); PERFORM pg_sleep(0.7); END $$"]),
        ("transaction_timeout lifted by a function's SET clause", &["SET transaction_timeout = 500", "DO $$ BEGIN PERFORM unlimited('pg_sleep(0.8)'); END $$", "DO $$ BEGIN PERFORM unlimited('1'); PERFORM pg_sleep(1); END $$"]),
        ("transaction_timeout runs from BEGIN", &["SET transaction_timeout = 500", "~800", "BEGIN", "SELECT pg_sleep(0.1)", "COMMIT", "BEGIN", "~800"]),
        ("transaction_timeout runs from AND CHAIN", &["SET transaction_timeout = 1000", "BEGIN", "SELECT pg_sleep(0.7)", "COMMIT AND CHAIN", "SELECT pg_sleep(0.7)", "ROLLBACK AND CHAIN", "~1300"]),
        ("transaction_timeout and a prepared transaction", &["SET transaction_timeout = 300", "BEGIN", "INSERT INTO u VALUES (77)", "PREPARE TRANSACTION 'limits'", "~700", "COMMIT PREPARED 'limits'"]),
    ];
    let holder = t.connect(DB).await;
    holder.batch_execute("CREATE FUNCTION limited(q text) RETURNS void LANGUAGE plpgsql SET lock_timeout = 200 AS $$ BEGIN EXECUTE 'SELECT ' || q; END $$;
        CREATE FUNCTION ended(q text) RETURNS void LANGUAGE plpgsql SET transaction_timeout = 300 AS $$ BEGIN EXECUTE 'SELECT ' || q; END $$;
        CREATE FUNCTION unlimited(q text) RETURNS void LANGUAGE plpgsql SET transaction_timeout = 0 AS $$ BEGIN EXECUTE 'SELECT ' || q; END $$;").await.unwrap();
    holder.batch_execute("CREATE TABLE t2 (v int); INSERT INTO t2 VALUES (0)").await.unwrap();
    holder.batch_execute("BEGIN; SELECT pg_advisory_xact_lock(7); UPDATE t SET v = v WHERE id = 5; UPDATE t2 SET v = v").await.unwrap();
    let mut running = Vec::new();
    for &(name, steps) in cases {
        let (c, ended) = connect_watched(t).await;
        running.push(tokio::spawn(async move {
            c.batch_execute("SET statement_timeout = 1500").await.unwrap();
            let mut got = Vec::new();
            for s in steps {
                match s.strip_prefix('~') {
                    Some(ms) => tokio::time::sleep(Duration::from_millis(ms.parse().unwrap())).await,
                    None => got.push(full(c.simple_query(s).await)),
                }
            }
            got.push(full(c.simple_query("SELECT 1").await));
            drop(c);
            let end = match tokio::time::timeout(Duration::from_secs(5), ended).await {
                Ok(Ok(Ok(()))) => "closed cleanly".to_string(),
                Ok(Ok(Err(e))) => full::<()>(Err(e)),
                _ => "still open".to_string(),
            };
            format!("{name}: {}; connection: {end}", got.join(", "))
        }));
    }
    let mut out = Vec::new();
    for r in running {
        out.push(r.await.unwrap());
    }
    holder.batch_execute("ROLLBACK").await.unwrap();
    out
}

/// A connection whose task's end (the error it ended with: a FATAL sent while idle) is kept.
async fn connect_watched(
    t: &Target,
) -> (Client, tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>) {
    let mut c = tokio_postgres::Config::new();
    c.host(&t.host).port(t.port).user("postgres").password(&t.password).dbname(DB);
    let (client, conn) = c.connect(NoTls).await.expect("connect");
    (client, tokio::spawn(conn))
}

/// An error in full (DETAIL and HINT too), process and transaction numbers masked.
fn full<T>(r: Result<T, tokio_postgres::Error>) -> String {
    let Err(e) = &r else { return "ok".into() };
    let Some(d) = e.as_db_error() else { return "connection closed".into() };
    let mask = |s: &str| {
        let mut out = String::new();
        let mut digits = false;
        for ch in s.chars() {
            if ch.is_ascii_digit() {
                if !digits {
                    out.push('N');
                }
                digits = true;
            } else {
                digits = false;
                out.push(ch);
            }
        }
        out
    };
    let mut s = format!("{} {} {}", d.severity(), d.code().code(), d.message());
    if let Some(x) = d.detail() {
        s.push_str(&format!(" (DETAIL: {})", mask(x)));
    }
    if let Some(x) = d.hint() {
        s.push_str(&format!(" (HINT: {x})"));
    }
    if let Some(x) = d.where_() {
        s.push_str(&format!(" (CONTEXT: {})", mask_tuple(x)));
    }
    s
}

/// Deadlocks (rows, relations, advisory locks: the victim's error, DETAIL, HINT, CONTEXT),
/// and what pg_cancel_backend / pg_terminate_backend do to a waiting, running or idle
/// session.
async fn deadlock_and_signal_cases(t: &Target) -> Vec<String> {
    let mut out = Vec::new();
    // (holder steps, victim steps; then the holder's last step waits and the victim's
    // closes the cycle: the victim runs the deadlock check first, deadlock_timeout 100ms.)
    let deadlocks: [(&str, &str, &str, &str, &str); 4] = [
        ("rows", "UPDATE t SET v = v WHERE id = 1", "UPDATE t SET v = v WHERE id = 2",
         "UPDATE t SET v = v WHERE id = 2", "UPDATE t SET v = v WHERE id = 1"),
        ("relations", "LOCK TABLE t IN SHARE MODE", "LOCK TABLE u IN SHARE MODE",
         "LOCK TABLE u IN EXCLUSIVE MODE", "LOCK TABLE t IN EXCLUSIVE MODE"),
        ("advisory", "SELECT pg_advisory_xact_lock(11)", "SELECT pg_advisory_xact_lock(12)",
         "SELECT pg_advisory_xact_lock(12)", "SELECT pg_advisory_xact_lock(11)"),
        // (Else the other, which has waited longer, is the victim.)
        ("deadlock_timeout changed inside the statement", "SELECT pg_advisory_xact_lock(11)",
         "COMMIT; SET deadlock_timeout = '10s'; BEGIN; SELECT pg_advisory_xact_lock(12)", "SELECT pg_advisory_xact_lock(12)",
         "DO $$ BEGIN SET LOCAL deadlock_timeout = '100ms'; PERFORM pg_advisory_xact_lock(11); END $$"),
    ];
    for (name, h1, v1, h2, v2) in deadlocks {
        let holder = t.connect(DB).await;
        let victim = t.connect(DB).await;
        holder.batch_execute(&format!("SET deadlock_timeout = '10s'; BEGIN; {h1}")).await.unwrap();
        victim.batch_execute(&format!("SET deadlock_timeout = '100ms'; BEGIN; {v1}")).await.unwrap();
        let waiting = tokio::spawn(async move {
            let r = full(holder.simple_query(h2).await);
            holder.batch_execute("ROLLBACK").await.unwrap();
            r
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let v = full(victim.simple_query(v2).await);
        victim.batch_execute("ROLLBACK").await.unwrap();
        let h = waiting.await.unwrap();
        out.push(format!("deadlock ({name}): victim {v}; the other {h}"));
    }
    // pg_cancel_backend / pg_terminate_backend of a session waiting, running, idle.
    let admin = t.connect(DB).await;
    let pid_of = async |c: &Client| -> i32 { c.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0) };
    for (name, signal, busy) in [
        ("cancel a lock wait", "pg_cancel_backend", Some("UPDATE t SET v = v WHERE id = 3")),
        ("cancel a sleep", "pg_cancel_backend", Some("SELECT pg_sleep(30)")),
        ("cancel an idle session", "pg_cancel_backend", None),
        ("terminate a lock wait", "pg_terminate_backend", Some("UPDATE t SET v = v WHERE id = 3")),
        ("terminate a sleep", "pg_terminate_backend", Some("SELECT pg_sleep(30)")),
        ("terminate an idle session", "pg_terminate_backend", None),
    ] {
        let holder = t.connect(DB).await;
        holder.batch_execute("BEGIN; SELECT v FROM t WHERE id = 3 FOR UPDATE").await.unwrap();
        let (victim, ended) = connect_watched(t).await;
        let victim = Arc::new(victim);
        let pid = pid_of(&victim).await;
        let run = busy.map(|q| {
            let q = q.to_string();
            let victim = victim.clone();
            tokio::spawn(async move { full(victim.simple_query(&q).await) })
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = full(admin.query(&format!("SELECT {signal}($1)"), &[&pid]).await);
        let got = match run {
            Some(r) => r.await.unwrap(),
            None => "idle".into(),
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let next = full(victim.simple_query("SELECT 1").await);
        drop(victim);
        let end = match tokio::time::timeout(Duration::from_secs(5), ended).await {
            Ok(Ok(Ok(()))) => "closed cleanly".to_string(),
            Ok(Ok(Err(e))) => full::<()>(Err(e)),
            _ => "still open".to_string(),
        };
        holder.batch_execute("ROLLBACK").await.unwrap();
        out.push(format!("{name}: {signal} {sent}; the session: {got}; then {next}; connection: {end}"));
    }
    out
}

/// A cancel that arrives while the session is idle in a transaction block cancels nothing:
/// the next statement runs.
async fn idle_cancel_case(t: &Target) -> String {
    let c = t.connect(DB).await;
    c.batch_execute("BEGIN").await.unwrap();
    c.cancel_token().cancel_query(NoTls).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let simple = outcome(c.simple_query("SELECT count(*) FROM generate_series(1, 300000)").await);
    c.cancel_token().cancel_query(NoTls).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let ext = outcome(c.query("SELECT count(*) FROM generate_series(1, $1)", &[&300000i32]).await);
    c.batch_execute("COMMIT").await.unwrap();
    format!("cancel while idle in a block: then simple {simple}; then extended {ext}")
}

/// A wait that never ends is a transcript line of its own, not a hung test.
async fn bounded(name: String, f: impl std::future::Future<Output = String>) -> String {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .unwrap_or_else(|_| format!("{name}: still waiting after 20 s"))
}

async fn transcript(t: &Target) -> Vec<String> {
    let admin = t.connect("postgres").await;
    admin.batch_execute(&format!("DROP DATABASE IF EXISTS {DB}")).await.unwrap();
    admin.batch_execute(&format!("CREATE DATABASE {DB}")).await.unwrap();
    let c = t.connect(DB).await;
    c.batch_execute(
        "CREATE TABLE t (id int PRIMARY KEY, v int);
         INSERT INTO t SELECT g, 0 FROM generate_series(1, 6) g;
         CREATE TABLE u (id int PRIMARY KEY);
         CREATE TABLE ex (r int4range, EXCLUDE USING gist (r WITH &&));
         CREATE TABLE parent (id int PRIMARY KEY);
         INSERT INTO parent VALUES (1);
         CREATE TABLE child (pid int REFERENCES parent);",
    )
    .await
    .unwrap();
    drop(c);
    let mut lines = Vec::new();
    let mut note = |line: String| {
        // (One line per case: a DETAIL's lines joined.)
        let line = line.replace('\n', " | ");
        eprintln!("{line}");
        lines.push(line);
    };
    for w in waits() {
        for end in [End::StatementTimeout, End::LockTimeout, End::LocalLockTimeout, End::Cancel] {
            for proto in [Proto::Simple, Proto::Extended] {
                let name = format!("{} / {end:?} / {proto:?}", w.name);
                note(bounded(name, case(t, &w, end, proto)).await);
            }
        }
    }
    for end in [End::StatementTimeout, End::LockTimeout, End::Cancel] {
        note(bounded(format!("portal / {end:?}"), portal_case(t, end)).await);
    }
    note(bounded("idle cancel".into(), idle_cancel_case(t)).await);
    for line in session_timeout_cases(t).await {
        note(line);
    }
    for line in changed_limit_cases(t).await {
        note(line);
    }
    for line in deadlock_and_signal_cases(t).await {
        note(line);
    }
    // Let the sessions end before dropping the database.
    tokio::time::sleep(Duration::from_millis(300)).await;
    admin.batch_execute(&format!("DROP DATABASE {DB} WITH (FORCE)")).await.unwrap();
    lines
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

const EXPECTED: &str = include_str!("wire_waits.expected");

#[test]
fn waits_end_by_timeouts_and_cancel() {
    let t = Target::engine();
    let got = runtime().block_on(transcript(&t)).join("\n") + "\n";
    if got != EXPECTED {
        let (g, e): (Vec<&str>, Vec<&str>) = (got.lines().collect(), EXPECTED.lines().collect());
        let mut diff: Vec<String> = (0..g.len().max(e.len()))
            .filter(|&i| g.get(i) != e.get(i))
            .map(|i| format!("-{}\n+{}", e.get(i).unwrap_or(&""), g.get(i).unwrap_or(&"")))
            .collect();
        diff.truncate(20);
        panic!("transcript differs from PostgreSQL's:\n{}", diff.join("\n"));
    }
}

#[test]
#[ignore]
fn record_reference_transcript() {
    let Ok(addr) = std::env::var("WIRE_WAITS_REF") else { return };
    let t = Target::reference(&addr);
    let got = runtime().block_on(transcript(&t));
    println!("{}", got.join("\n"));
}

