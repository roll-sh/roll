//! Users and privileges against what a MySQL 8.4.13 answered: `tests/access/*.txt`, which
//! `record.py` there played on a real one. What roll answers otherwise is in `differs.txt` there,
//! with why; `ROLL_ACCESS=write` writes the list anew, to be read before it is kept.

#[path = "../../tests/support/mod.rs"]
#[allow(clippy::duplicate_mod)]
mod support;

#[path = "review.rs"]
mod review;

use super::account::{Account, LoginRecord, Managed, Verifier, Who, root};
use crate::api::{Access, ClientOptions, Login};
use crate::session::Session;
use crate::{Directory, Engine};
use async_trait::async_trait;
use mysql_types::error::Level;
use mysql_types::{Error, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use support::{Server, Text};

/// A control plane's records, as `mysql-control` keeps them.
#[derive(Default)]
struct Records {
    logins: Mutex<Vec<LoginRecord>>,
    managed: Mutex<Vec<Managed>>,
}

#[async_trait]
impl Directory for Records {
    async fn managed(&self) -> Result<Vec<Managed>> {
        Ok(self.managed.lock().unwrap().clone())
    }

    async fn put(&self, login: LoginRecord) -> Result<()> {
        let mut all = self.logins.lock().unwrap();
        let before = all.iter().find(|l| l.id == login.id).map_or(Verifier::None, |l| l.verifier);
        all.retain(|l| l.id != login.id && (&l.user, &l.host) != (&login.user, &login.host));
        let verifier = if login.verifier == Verifier::Unchanged { before } else { login.verifier };
        all.push(LoginRecord { verifier, ..login });
        Ok(())
    }

    async fn remove(&self, id: u64) -> Result<()> {
        self.logins.lock().unwrap().retain(|l| l.id != id);
        Ok(())
    }
}

/// A server whose `root@localhost` has what a real one's has.
async fn with_root(records: &Arc<Records>) -> Server {
    let s = Server::start_with(Some(records.clone())).await;
    let mut d = s.engine.accounts.change(&Default::default()).await.unwrap();
    let who = Who::new("root", "localhost");
    d.new.accounts.insert(who.clone(), Account { who, id: 1, grants: root(), ..Account::default() }.into());
    d.commit().await.unwrap();
    s
}

async fn log_in(engine: &Arc<Engine>, user: &str, database: Option<&str>) -> Result<Session> {
    static NEXT: AtomicU32 = AtomicU32::new(1000);
    let known = engine.accounts.known().await?;
    let its: Vec<LoginRecord> = known.accounts.values().filter(|a| a.who.user == user).map(|a| LoginRecord {
        id: a.managed.map_or(a.id, |at| at as u64), user: user.into(), host: a.who.host.clone(), verifier: Verifier::None, locked: a.locked, require_tls: false, max_connections: 0, owners: a.managed.is_some(), before: None,
    }).collect();
    let Some(a) = LoginRecord::choose(&its, "127.0.0.1".parse().unwrap()) else {
        return Err(Error::new(1045, format!("Access denied for user '{user}'@'localhost' (using password: YES)")));
    };
    engine.connect(Login {
        connection_id: NEXT.fetch_add(1, Ordering::Relaxed),
        user: user.into(),
        host: "localhost".into(),
        access: Access::Account { host: a.host.clone(), id: a.id, owners: a.owners },
        database: database.map(Into::into),
        collation: 255,
        options: ClientOptions::default(),
        ..Login::default()
    }).await
}

/// An answer as the recordings have it.
async fn answer(s: &mut Session, sql: &str) -> Vec<String> {
    let mut sink = Text::default();
    let failed = s.execute(sql.as_bytes(), &mut sink).await.err();
    let mut out: Vec<String> = sink.lines.iter().filter(|l| !l.starts_with("ok ")).map(|l| format!("| {}", l.replace('|', " | ").replace('\n', "\\n"))).collect();
    match failed {
        Some(e) => out.push(said(&e)),
        None => out.extend(s.warnings.kept.iter().filter(|w| w.level != Level::Error).map(|w| {
            format!("? {} {} {}", if w.level == Level::Note { "Note" } else { "Warning" }, w.code, w.message)
        })),
    }
    out
}

fn said(e: &Error) -> String {
    format!("! {} {} {}", e.code, e.sqlstate(), e.message)
}

/// Nobody has an empty password here, and rows without an order have none.
fn same(sql: &str, mut a: Vec<String>, mut b: Vec<String>) -> bool {
    let sql = sql.to_lowercase();
    if sql.starts_with("select") && !sql.contains("order by") {
        a.sort();
        b.sort();
    }
    let plain = |v: Vec<String>| v.into_iter().map(|l| l.trim_end().replace("(using password: NO)", "(using password: YES)")).collect::<Vec<_>>();
    plain(a) == plain(b)
}

/// The lines of a script, each with its answer.
fn script(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for l in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        match l.strip_prefix("  ") {
            Some(a) => out.last_mut().expect("an answer follows its line").1.push(a.into()),
            None => out.push((l.into(), vec![])),
        }
    }
    out
}

async fn play(name: &str, text: &str) -> Vec<(String, Vec<String>, Vec<String>)> {
    let s = with_root(&Arc::default()).await;
    let mut sessions: HashMap<String, Session> = HashMap::new();
    let mut out = vec![];
    for (line, theirs) in script(text) {
        let (who, sql) = line.split_once(": ").expect("who: statement");
        let key = who.trim_end_matches('+').to_string();
        if who.ends_with('+') || !sessions.contains_key(&key) {
            let (user, db) = key.split_once('/').map_or((&key[..], None), |(u, d)| (u, Some(d)));
            match log_in(&s.engine, user, db).await {
                Ok(new) => drop(sessions.insert(key.clone(), new)),
                Err(e) => {
                    out.push((format!("{name} {line}"), theirs, vec![said(&e)]));
                    continue;
                }
            }
        }
        let ours = answer(sessions.get_mut(&key).unwrap(), sql).await;
        // A new password ends the connections of the old one, on purpose. Whoever it was connects again.
        if let Some((user, _)) = sql.strip_prefix("alter user ").and_then(|s| s.split_once(" identified by ")) {
            sessions.retain(|k, _| *k == key || k.split('/').next() != Some(user));
        }
        out.push((format!("{name} {line}"), theirs, ours));
    }
    out
}

const HEADER: &str = "\
# Lines of the scripts here that roll answers otherwise, and what it says (tests.rs in src/access).
# On purpose (docs/databases/mysql-users.md):
# - a weak password is refused (1819), and what of a user's options isn't kept, by name (1235);
# - what changes of an account is felt at once, by those who are connected too;
# - who granted what isn't kept, and there are no proxy users;
# - mysql isn't among the databases that are shown, and there is no sys;
# - a column that isn't one's own to read isn't compared in USING and NATURAL either: the server does;
# - an account that was granted a role with SYSTEM_USER has it, whether the role is active or not.
# Not there yet, so that this list gets shorter with them:
# - EXPLAIN's note; anonymous users; CHECKSUM TABLE and HELP; temporary tables made in functions.
";

#[tokio::test(flavor = "multi_thread")]
async fn users_and_privileges_are_the_servers() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/access");
    let mut plays = vec![];
    for name in [
        "grants", "users", "roles", "columns", "partial", "meta", "denied", "more", "names", "siblings", "temporary", "triggers", "functions", "hidden", "definers", "definitions", "givers", "patterns", "rv2_same", "rv2_triggers", "rv2_more", "new_row", "divided_types",
    ] {
        let text = std::fs::read_to_string(dir.join(format!("{name}.txt"))).unwrap();
        plays.push(tokio::spawn(async move { play(name, &text).await }));
    }
    let known: HashMap<String, Vec<String>> = script(&std::fs::read_to_string(dir.join("differs.txt")).unwrap_or_default()).into_iter().collect();
    let (mut wrong, mut list) = (vec![], String::new());
    let (mut lines, mut differ) = (0, 0);
    let mut seen = BTreeSet::new();
    for p in plays {
        let mut times: HashMap<String, u32> = HashMap::new();
        for (line, theirs, ours) in p.await.unwrap() {
            lines += 1;
            let n = times.entry(line.clone()).or_default();
            *n += 1;
            let line = if *n > 1 { format!("{line} #{n}") } else { line };
            let sql = line.split_once(": ").unwrap().1.to_string();
            if same(&sql, theirs.clone(), ours.clone()) {
                continue;
            }
            differ += 1;
            seen.insert(line.clone());
            list += &format!("{line}\n{}", ours.iter().map(|l| format!("  {}\n", l.trim_end())).collect::<String>());
            if known.get(&line).is_none_or(|k| !same(&sql, k.clone(), ours.clone())) {
                wrong.push(format!("{line}\n  theirs: {}\n  ours:   {}", theirs.join("\n          "), ours.join("\n          ")));
            }
        }
    }
    eprintln!("{lines} lines, {differ} differ from the server's");
    if std::env::var("ROLL_ACCESS").is_ok_and(|v| v == "write") {
        std::fs::write(dir.join("differs.txt"), format!("{HEADER}{list}")).unwrap();
        eprintln!("{}", wrong.join("\n"));
        return;
    }
    let gone: Vec<_> = known.keys().filter(|k| !seen.contains(*k)).collect();
    assert!(gone.is_empty(), "these are the server's by now: take them out of differs.txt: {gone:#?}");
    assert!(wrong.is_empty(), "{} lines:\n{}", wrong.len(), wrong.join("\n"));
}

/// Statements of every kind the parser knows, and what is said to a user who may do nothing. `0`: it
/// is theirs to do. No code at all: allowed as far as privileges go, but there is no such thing here.
const EVERY_KIND: &[(&str, Option<u16>)] = &[
    ("SELECT * FROM app.t", Some(1142)), ("SELECT 1 INTO OUTFILE '/tmp/x'", Some(1227)), ("SELECT 1", Some(0)),
    ("INSERT INTO app.t VALUES (1, 2)", Some(1142)), ("REPLACE INTO app.t VALUES (1, 2)", Some(1142)), ("UPDATE app.t SET b = 1", Some(1142)),
    ("DELETE FROM app.t", Some(1142)), ("LOAD DATA INFILE '/etc/passwd' INTO TABLE app.t", Some(1045)), ("LOAD DATA LOCAL INFILE 'x' INTO TABLE app.t", Some(1142)),
    ("DO 1", Some(0)), ("CALL app.p()", Some(1370)), ("HANDLER app.t OPEN", Some(1142)),
    ("CREATE DATABASE other", Some(1044)), ("ALTER DATABASE app COLLATE utf8mb4_bin", Some(1044)), ("DROP DATABASE app", Some(1044)),
    ("CREATE TABLE app.n (a INT)", Some(1142)), ("ALTER TABLE app.t ADD c INT", Some(1142)), ("DROP TABLE app.t", Some(1142)), ("TRUNCATE TABLE app.t", Some(1142)),
    ("RENAME TABLE app.t TO app.u", Some(1142)), ("CREATE INDEX i ON app.t (b)", Some(1142)), ("DROP INDEX i ON app.t", Some(1142)),
    ("CREATE VIEW app.w AS SELECT 1", Some(1142)), ("ALTER VIEW app.v AS SELECT 1", Some(1142)), ("DROP VIEW app.v", Some(1142)),
    ("CREATE TRIGGER app.g BEFORE INSERT ON app.t FOR EACH ROW SET NEW.b = 1", Some(1142)), ("DROP TRIGGER app.g", Some(1360)),
    ("CREATE PROCEDURE app.p() SELECT 1", Some(1044)), ("ALTER PROCEDURE app.p COMMENT 'x'", Some(1370)), ("DROP PROCEDURE app.p", Some(1370)),
    ("CREATE EVENT app.e ON SCHEDULE EVERY 1 DAY DO SELECT 1", Some(1044)), ("ALTER EVENT app.e DISABLE", Some(1044)), ("DROP EVENT app.e", Some(1044)),
    ("CREATE USER x", Some(1227)), ("ALTER USER other ACCOUNT LOCK", Some(1227)), ("DROP USER other", Some(1227)), ("RENAME USER other TO x", Some(1227)),
    ("CREATE ROLE x", Some(1227)), ("DROP ROLE other", Some(1227)), ("SET ROLE other", Some(3530)), ("SET DEFAULT ROLE NONE TO other", Some(1227)),
    ("SET PASSWORD FOR other = 'x'", Some(1044)), ("GRANT SELECT ON app.t TO nobody", Some(1142)), ("REVOKE SELECT ON app.t FROM other", Some(1142)),
    ("BEGIN", Some(0)), ("COMMIT", Some(0)), ("ROLLBACK", Some(0)), ("SAVEPOINT a", Some(0)), ("ROLLBACK TO a", Some(1305)), ("RELEASE SAVEPOINT a", Some(1305)),
    ("SET GLOBAL TRANSACTION READ ONLY", Some(1227)), ("SET TRANSACTION READ ONLY", Some(0)), ("XA RECOVER", Some(1401)), ("LOCK TABLES app.t READ", Some(1044)), ("UNLOCK TABLES", Some(0)), ("LOCK INSTANCE FOR BACKUP", Some(1227)), ("UNLOCK INSTANCE", Some(1227)),
    ("SET GLOBAL sql_mode = ''", Some(1227)), ("SET GLOBAL partial_revokes = 1", Some(1227)), ("SET SESSION sql_log_bin = 0", Some(1227)), ("SET @a = 1", Some(0)),
    ("USE app", Some(1044)), ("PREPARE s FROM 'SELECT * FROM app.t'", Some(1142)), ("PREPARE s FROM 'DROP TABLE app.t'", Some(1142)), ("EXECUTE s", Some(1243)),
    ("DEALLOCATE PREPARE s", Some(1243)), ("KILL 1", Some(1095)),
    ("SHOW TABLES FROM app", Some(1044)), ("SHOW CREATE TABLE app.t", Some(1142)), ("SHOW GRANTS FOR other", Some(1142)), ("SHOW CREATE USER other", Some(1044)),
    ("EXPLAIN SELECT * FROM app.t", Some(1142)), ("DESCRIBE app.t", Some(1142)), ("HELP 'x'", Some(0)),
    ("ANALYZE TABLE app.t", Some(1142)), ("CHECK TABLE app.t", Some(1142)), ("FLUSH PRIVILEGES", Some(1227)), ("FLUSH TABLES", Some(1227)),
    ("SIGNAL SQLSTATE '45000'", Some(1644)), ("GET DIAGNOSTICS @a = NUMBER", Some(0)), ("SHUTDOWN", None), ("INSTALL PLUGIN x SONAME 'x'", None),
];

#[tokio::test(flavor = "multi_thread")]
async fn every_kind_of_statement_asks_for_what_it_needs() {
    let s = with_root(&Arc::default()).await;
    let mut admin = log_in(&s.engine, "root", None).await.unwrap();
    for sql in ["CREATE DATABASE app", "CREATE TABLE app.t (a INT PRIMARY KEY, b INT)", "CREATE VIEW app.v AS SELECT a FROM app.t", "CREATE USER nobody, other"] {
        assert_eq!(answer(&mut admin, sql).await, [""; 0], "{sql}");
    }
    let mut nobody = log_in(&s.engine, "nobody", None).await.unwrap();
    let mut kinds = BTreeSet::new();
    for (sql, code) in EVERY_KIND {
        let sql = sql.replace("KILL 1", &format!("KILL {}", admin.login().connection_id));
        let kind = format!("{:?}", mysql_parser::parse(sql.as_bytes(), &Default::default()).unwrap().statement.kind);
        kinds.insert(kind.split(|c: char| !c.is_alphanumeric()).next().unwrap().to_string());
        let got = nobody.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
        assert_eq!(got, code.unwrap_or(1235), "{sql}");
    }
    // The parser's own list of them.
    let source = include_str!("../../../mysql-parser/src/ast/mod.rs");
    let all: BTreeSet<String> = source.split("pub enum StatementKind {").nth(1).unwrap().split("\n}").next().unwrap().lines()
        .filter(|l| l.starts_with("    ") && l[4..].starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|l| l.trim().split(|c: char| !c.is_alphanumeric()).next().unwrap().to_string()).collect();
    let missing: Vec<_> = all.difference(&kinds).collect();
    // Only a stored program has these, which has no text of its own to say here.
    assert_eq!(missing, ["Program"], "say what a user without privileges is told");
    assert!(answer(&mut admin, "SELECT * FROM app.t").await.is_empty(), "nothing was done");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_user_has_what_a_customer_may_have() {
    let records = Arc::new(Records::default());
    records.managed.lock().unwrap().extend([
        Managed { name: "app".into(), read_only: false, created_ms: 5 }, Managed { name: "reader".into(), read_only: true, created_ms: 6 },
    ]);
    let s = Server::start_with(Some(records.clone())).await;
    let mut app = log_in(&s.engine, "app", None).await.unwrap();
    let code = async |s: &mut Session, sql: &str| s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
    for (sql, want) in [
        ("CREATE DATABASE app", 0), ("CREATE TABLE app.t (a INT)", 0), ("INSERT INTO app.t VALUES (1)", 0), ("CREATE VIEW app.v AS SELECT * FROM app.t", 0),
        ("CREATE USER shop IDENTIFIED BY 'correct horse battery'", 0), ("GRANT ALL ON app.* TO shop WITH GRANT OPTION", 0), ("GRANT ALL ON `%`.* TO shop", 0), ("CREATE ROLE r", 0),
        ("GRANT r TO shop", 0), ("SET GLOBAL partial_revokes = 1", 0), ("SET GLOBAL partial_revokes = 0", 0),
        // Files, the server itself, replication, and what a managed MySQL keeps too.
        ("SELECT 1 INTO OUTFILE '/tmp/x'", 1227), ("LOAD DATA INFILE '/etc/passwd' INTO TABLE app.t", 1045), ("GRANT FILE ON *.* TO shop", 1045), ("GRANT ALL ON *.* TO shop", 1045),
        ("GRANT SUPER ON *.* TO shop", 1045), ("GRANT SYSTEM_USER ON *.* TO shop", 1227), ("GRANT SYSTEM_VARIABLES_ADMIN ON *.* TO shop", 1227),
        ("SET GLOBAL max_connections = 5", 1227), ("SET PERSIST sql_mode = ''", 1227), ("SHOW BINLOG EVENTS", 1227), ("GRANT REPLICATION SLAVE ON *.* TO shop", 1045),
        // Backups' tools ask about replicas, and there are none; and they lock the definitions, which are the customer's own.
        ("SHOW REPLICA STATUS", 0), ("SHOW BINARY LOGS", 1381), ("LOCK INSTANCE FOR BACKUP", 0), ("UNLOCK INSTANCE", 0),
        ("CREATE TABLE app.d (a INT) DATA DIRECTORY = '/tmp'", 1045),
        // Its name and password are the API's.
        ("ALTER USER app IDENTIFIED BY 'correct horse battery'", 1396), ("SET PASSWORD = 'correct horse battery'", 1396), ("DROP USER reader", 1396),
        ("RENAME USER reader TO writer", 1396), ("ALTER USER reader ACCOUNT LOCK", 1396), ("DROP USER roll", 1396), ("CREATE USER 'roll'@'10.%'", 1396),
        // Nor can another account be that user for whoever comes from one address.
        ("CREATE USER app@'10.1.2.3' IDENTIFIED BY 'correct horse battery'", 1396), ("CREATE USER IF NOT EXISTS reader@localhost", 1396), ("CREATE ROLE app@'10.%'", 1396),
        ("RENAME USER shop TO app@'10.%'", 1396), ("CREATE USER IF NOT EXISTS app IDENTIFIED BY 'correct horse battery'", 0), ("CREATE USER App@'10.%' IDENTIFIED BY 'correct horse battery'", 0),
    ] {
        assert_eq!(code(&mut app, sql).await, want, "{sql}");
    }
    let mut reader = log_in(&s.engine, "reader", None).await.unwrap();
    for (sql, want) in [("SELECT * FROM app.v", 0), ("INSERT INTO app.t VALUES (2)", 1142), ("CREATE USER x", 1227), ("SHOW CREATE VIEW app.v", 0),
        // It can't stand in the way of those who write either, nor see or end what they do.
        ("FLUSH TABLES WITH READ LOCK", 1227), ("FLUSH TABLES app.t WITH READ LOCK", 1227), ("LOCK TABLES app.t READ", 1044), ("LOCK TABLES app.t WRITE", 1044),
    ] {
        assert_eq!(code(&mut reader, sql).await, want, "{sql}");
    }
    assert_eq!(code(&mut reader, &format!("KILL {}", app.login().connection_id)).await, 1095);
    assert_eq!(answer(&mut reader, "SELECT COUNT(*) FROM performance_schema.processlist").await, ["| 1"]);
    assert_eq!(answer(&mut app, "SELECT COUNT(*) FROM performance_schema.processlist").await, ["| 2"]);
    // What SQL grants to a user of the API goes when that user does.
    assert_eq!(code(&mut app, "GRANT INSERT ON app.t TO reader").await, 0);
    assert_eq!(code(&mut reader, "INSERT INTO app.t VALUES (2)").await, 0);
    records.managed.lock().unwrap()[1].created_ms = 7;
    s.engine.users_changed();
    assert_eq!(code(&mut reader, "SELECT 1").await, 1045, "a session of the one before");
    let mut reader = log_in(&s.engine, "reader", None).await.unwrap();
    assert_eq!(code(&mut reader, "INSERT INTO app.t VALUES (2)").await, 1142);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_only_the_control_planes_and_never_shown() {
    let records = Arc::new(Records::default());
    let s = with_root(&records).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let one = |user: &str| records.logins.lock().unwrap().iter().find(|l| l.user == user).cloned();
    let run = async |s: &mut Session, sql: &str| assert_eq!(answer(s, sql).await, [""; 0], "{sql}");
    run(&mut root, "CREATE USER shop@'10.%' IDENTIFIED BY 'correct horse battery' REQUIRE SSL WITH MAX_USER_CONNECTIONS 5").await;
    run(&mut root, "CREATE USER bare").await;
    let shop = one("shop").unwrap();
    let Verifier::Is(kept) = shop.verifier else { panic!("a password was given") };
    assert_eq!(kept, super::password::verifier(b"correct horse battery", "shop").unwrap());
    assert!(shop.require_tls && shop.max_connections == 5 && shop.host == "10.%");
    assert!(one("bare").unwrap().verifier == Verifier::None, "without a password nobody logs in");

    let hex = kept.iter().map(|b| format!("{b:02x}")).collect::<String>();
    for sql in ["SHOW CREATE USER shop@'10.%'", "SELECT * FROM mysql.user", "SHOW GRANTS FOR shop@'10.%'"] {
        let shown = answer(&mut root, sql).await.join("\n").to_lowercase();
        assert!(shown.contains("shop") && !shown.contains(&hex) && !shown.contains("horse"), "{shown}");
    }
    assert!(!format!("{shop:?}").to_lowercase().contains(&hex));

    // A new name keeps the password, a lock closes it, and a drop leaves nothing.
    run(&mut root, "RENAME USER shop@'10.%' TO store").await;
    assert!(one("shop").is_none() && one("store").unwrap().verifier == shop.verifier);
    run(&mut root, "ALTER USER store ACCOUNT LOCK").await;
    assert!(one("store").unwrap().locked);
    run(&mut root, "ALTER USER store IDENTIFIED BY 'another horse battery' ACCOUNT UNLOCK").await;
    assert!(one("store").unwrap().verifier != shop.verifier);
    run(&mut root, "DROP USER store").await;
    assert!(one("store").is_none());

    for (sql, code) in [
        ("CREATE USER w IDENTIFIED BY 'short'", 1819), ("CREATE USER w IDENTIFIED BY 'Password-2026'", 1819), ("CREATE USER w IDENTIFIED WITH mysql_native_password BY 'x'", 1524),
        ("CREATE USER w IDENTIFIED WITH caching_sha2_password AS 'x'", 1235),
    ] {
        assert_eq!(root.execute(sql.as_bytes(), &mut Text::default()).await.unwrap_err().code, code, "{sql}");
    }
    assert!(one("w").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_an_account_is_felt_at_once_and_stays() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let code = async |s: &mut Session, sql: &str| s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
    for sql in ["CREATE DATABASE app", "CREATE TABLE app.t (a INT)", "CREATE USER a, b", "CREATE ROLE r", "GRANT SELECT ON app.* TO r", "GRANT r TO a", "GRANT INSERT ON app.t TO b"] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut a = log_in(&s.engine, "a", None).await.unwrap();
    let b = log_in(&s.engine, "b", None).await.unwrap();
    assert_eq!(code(&mut a, "SET ROLE r").await, 0);
    assert_eq!(code(&mut a, "SELECT * FROM app.t").await, 0);
    // A password that expires while a connection sleeps is asked for at the next login, not when it wakes.
    assert_eq!(code(&mut root, "ALTER USER b PASSWORD EXPIRE").await, 0);
    let access = b.login().access.clone();
    let mut b = s.engine.wake(b.sleep().map_err(|_| ()).unwrap(), access).await.unwrap();
    assert_eq!(code(&mut b, "INSERT INTO app.t VALUES (0)").await, 0);
    assert_eq!(log_in(&s.engine, "b", None).await.err().map(|e| e.code), Some(1862));
    assert_eq!(code(&mut b, "DELETE FROM app.t").await, 1142);
    assert_eq!(code(&mut root, "TRUNCATE app.t").await, 0);
    // Asleep it keeps its roles.
    let mut a = s.engine.wake(a.sleep().map_err(|_| ()).unwrap(), log_in(&s.engine, "a", None).await.unwrap().login().access.clone()).await.unwrap();
    assert_eq!(code(&mut a, "SELECT * FROM app.t").await, 0);
    assert_eq!(code(&mut root, "REVOKE SELECT ON app.* FROM r").await, 0);
    assert_eq!(code(&mut a, "SELECT * FROM app.t").await, 1142);
    assert_eq!(code(&mut b, "INSERT INTO app.t VALUES (1)").await, 0);

    // A drop ends the sessions there are, and one asleep doesn't wake as whoever has the name next.
    let access = a.login().access.clone();
    let asleep = a.sleep().map_err(|_| ()).unwrap();
    assert_eq!(code(&mut root, "DROP USER a, b").await, 0);
    assert_eq!(code(&mut b, "SELECT 1").await, 1927);
    assert_eq!(code(&mut root, "CREATE USER a").await, 0);
    assert_eq!(s.engine.wake(asleep, access).await.err().unwrap().code, 1045);

    assert_eq!(code(&mut root, "GRANT SELECT ON app.t TO a").await, 0);
    drop(root);
    let s = s.restart().await;
    let mut a = log_in(&s.engine, "a", None).await.unwrap();
    assert_eq!(answer(&mut a, "SELECT * FROM app.t").await, ["| 1"]);
    assert_eq!(answer(&mut a, "SHOW GRANTS").await, ["| GRANT USAGE ON *.* TO `a`@`%`", "| GRANT SELECT ON `app`.`t` TO `a`@`%`"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_gives_more_than_they_have() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let code = async |s: &mut Session, sql: &str| s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
    for sql in [
        "CREATE DATABASE hr", "CREATE TABLE hr.pay (a INT)", "CREATE USER boss, friend", "SET GLOBAL partial_revokes = 1",
        "GRANT SELECT ON *.* TO boss WITH GRANT OPTION", "REVOKE SELECT ON hr.* FROM boss",
    ] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut boss = log_in(&s.engine, "boss", None).await.unwrap();
    for (sql, want) in [("SELECT * FROM hr.pay", 1142), ("GRANT SELECT ON hr.* TO friend", 1044), ("GRANT SELECT ON *.* TO friend", 0), ("GRANT INSERT ON *.* TO boss", 1045)] {
        assert_eq!(code(&mut boss, sql).await, want, "{sql}");
    }
    let mut friend = log_in(&s.engine, "friend", None).await.unwrap();
    assert_eq!(code(&mut friend, "SELECT * FROM hr.pay").await, 1142);
}

#[tokio::test(flavor = "multi_thread")]
async fn views_triggers_and_routines_do_what_their_definer_may() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let code = async |s: &mut Session, sql: &str| s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
    for sql in [
        "CREATE DATABASE app", "CREATE TABLE app.t (a INT PRIMARY KEY, b INT)", "CREATE TABLE app.log (a INT)", "INSERT INTO app.t VALUES (1, 1)", "CREATE USER maker, user",
        "GRANT SELECT, CREATE VIEW, CREATE ROUTINE, TRIGGER ON app.* TO maker",
    ] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut maker = log_in(&s.engine, "maker", None).await.unwrap();
    for sql in [
        "CREATE VIEW app.v AS SELECT a, b FROM app.t", "CREATE VIEW app.w AS SELECT a, b FROM app.v",
        "CREATE FUNCTION app.top() RETURNS INT READS SQL DATA RETURN (SELECT MAX(b) FROM app.t)",
        "CREATE FUNCTION app.mine() RETURNS INT READS SQL DATA SQL SECURITY INVOKER RETURN (SELECT MAX(b) FROM app.t)",
        "CREATE PROCEDURE app.wipe() DELETE FROM app.t", "CREATE VIEW app.f AS SELECT app.mine() AS m",
        "CREATE TRIGGER app.g AFTER INSERT ON app.t FOR EACH ROW INSERT INTO app.log VALUES (NEW.a)",
    ] {
        assert_eq!(code(&mut maker, sql).await, 0, "{sql}");
    }
    // Who makes a routine may call it, and what it does is still what its definer may.
    assert_eq!(answer(&mut maker, "SHOW GRANTS").await.iter().filter(|l| l.contains("ROUTINE `app`") || l.contains("FUNCTION `app`") || l.contains("PROCEDURE `app`")).count(), 3);
    assert_eq!(code(&mut maker, "CALL app.wipe()").await, 1142);
    for sql in ["GRANT SELECT, INSERT, UPDATE, DELETE ON app.w TO user", "GRANT SELECT ON app.f TO user", "GRANT INSERT ON app.t TO user", "GRANT EXECUTE ON FUNCTION app.top TO user", "GRANT EXECUTE ON FUNCTION app.mine TO user"] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut user = log_in(&s.engine, "user", None).await.unwrap();
    assert_eq!(answer(&mut user, "SELECT b FROM app.w").await, ["| 1"]);
    assert_eq!(answer(&mut user, "SELECT app.top()").await, ["| 1"]);
    assert_eq!(code(&mut user, "SELECT app.mine()").await, 1142, "with one's own rights");
    assert_eq!(answer(&mut user, "SELECT m FROM app.f").await, ["| 1"], "in a view its definer calls");
    // The user may change the view, and the maker of it not the table.
    for sql in ["UPDATE app.w SET b = 2", "DELETE FROM app.w", "INSERT INTO app.w VALUES (2, 2)", "REPLACE INTO app.w VALUES (1, 2)"] {
        assert_eq!(code(&mut user, sql).await, 1356, "{sql}");
    }
    assert_eq!(code(&mut user, "INSERT INTO app.t VALUES (5, 5)").await, 1142, "its trigger writes as one who may not");
    assert_eq!(answer(&mut root, "SELECT COUNT(*) FROM app.t").await, ["| 1"]);
    for sql in ["GRANT UPDATE (b) ON app.v TO maker", "GRANT UPDATE (b) ON app.t TO maker", "GRANT INSERT ON app.log TO maker"] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    assert_eq!(code(&mut user, "UPDATE app.w SET b = 2").await, 0);
    assert_eq!(code(&mut user, "UPDATE app.w SET a = 3").await, 1356);
    assert_eq!(code(&mut user, "INSERT INTO app.t VALUES (5, 5)").await, 0);
    assert_eq!(answer(&mut root, "SELECT * FROM app.log").await, ["| 5"]);
    // Another routine of the name is nobody's to call yet.
    assert_eq!(code(&mut root, "DROP FUNCTION app.top").await, 0);
    assert_eq!(code(&mut root, "CREATE FUNCTION app.top() RETURNS INT DETERMINISTIC RETURN 7").await, 0);
    assert_eq!(code(&mut user, "SELECT app.top()").await, 1370);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_temporary_table_is_its_makers_and_opens_nothing_else() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let code = async |s: &mut Session, sql: &str| s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0);
    for sql in [
        "CREATE DATABASE app", "CREATE TABLE app.t (a INT)", "INSERT INTO app.t VALUES (1)", "CREATE USER poor, user", "GRANT CREATE VIEW, SELECT ON app.* TO poor",
    ] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut poor = log_in(&s.engine, "poor", None).await.unwrap();
    assert_eq!(code(&mut poor, "CREATE VIEW app.v AS SELECT a FROM app.t").await, 0);
    for sql in ["REVOKE SELECT ON app.* FROM poor", "GRANT CREATE TEMPORARY TABLES ON app.* TO user", "GRANT SELECT ON app.v TO user", "CREATE SQL SECURITY INVOKER VIEW app.w AS SELECT a FROM app.t", "GRANT SELECT ON app.w TO user"] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut user = log_in(&s.engine, "user", None).await.unwrap();
    assert_eq!(code(&mut user, "SELECT a FROM app.t").await, 1142);
    for sql in ["CREATE TEMPORARY TABLE app.t (a INT)", "INSERT INTO app.t VALUES (7)", "UPDATE app.t SET a = 8", "SELECT * FROM app.t FOR UPDATE", "DESCRIBE app.t"] {
        assert_eq!(code(&mut user, sql).await, 0, "{sql}");
    }
    assert_eq!(answer(&mut user, "SELECT a FROM app.t").await, ["| 8"]);
    // Neither those who look at the table of the name through a view, nor the name itself.
    assert_eq!(code(&mut user, "SELECT a FROM app.v").await, 1356);
    assert_eq!(code(&mut user, "SELECT a FROM app.w").await, 1356);
    assert_eq!(code(&mut user, "LOCK TABLES app.t READ").await, 1044);
    assert_eq!(code(&mut user, "DROP VIEW app.t").await, 1142);
    assert_eq!(code(&mut user, "DROP TABLE app.t").await, 0);
    assert_eq!(code(&mut user, "DROP TABLE app.t").await, 1142, "now it is the other one");
    assert_eq!(answer(&mut root, "SELECT a FROM app.t").await, ["| 1"]);
}

/// DROP PROCEDURE is killed when the routine is gone, and what was granted on it isn't yet: another change of users is under way. The
/// grants go all the same, or who had them could call the next one of its name.
#[tokio::test]
async fn a_dropped_routines_grants_go_also_when_that_is_killed() {
    let s = with_root(&Arc::default()).await;
    let (mut root, mut other) = (log_in(&s.engine, "root", None).await.unwrap(), log_in(&s.engine, "root", None).await.unwrap());
    for sql in ["CREATE DATABASE app", "CREATE PROCEDURE app.p() SELECT 1", "CREATE ROLE runs", "GRANT EXECUTE ON PROCEDURE app.p TO runs"] {
        assert_eq!(answer(&mut root, sql).await, Vec::<String>::new(), "{sql}");
    }
    let killer = root.killer();
    let turn = s.engine.accounts.change(&Default::default()).await.unwrap();
    let drops = tokio::spawn(async move {
        answer(&mut root, "DROP PROCEDURE app.p").await;
    });
    let gone = async {
        while answer(&mut other, "SELECT COUNT(*) FROM information_schema.routines WHERE routine_schema = 'app'").await != ["| 0"] {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), gone).await.expect("the routine goes first");
    killer.kill_query();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    drop(turn);
    drops.await.unwrap();
    assert_eq!(answer(&mut other, "CREATE PROCEDURE app.p() SELECT 2").await, Vec::<String>::new());
    let grants = answer(&mut other, "SHOW GRANTS FOR runs").await;
    assert!(!grants.is_empty() && grants.iter().all(|g| !g.contains("PROCEDURE")), "{grants:?}");
}
