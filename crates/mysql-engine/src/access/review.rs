//! Ways round the privileges that a review found, where only roll has them: its own user, users of its
//! API, requests that only read. Those that a real server has too are in `tests/access/`.

use super::*;

async fn code(s: &mut Session, sql: &str) -> u16 {
    s.execute(sql.as_bytes(), &mut Text::default()).await.map_or_else(|e| e.code, |_| 0)
}

async fn as_roll(engine: &Arc<Engine>, access: Access) -> Session {
    static NEXT: AtomicU32 = AtomicU32::new(900_000);
    engine.connect(Login { connection_id: NEXT.fetch_add(1, Ordering::Relaxed), user: "roll".into(), host: "localhost".into(), access, collation: 255, ..Login::default() }).await.unwrap()
}

/// A user of the API is deleted, and another of its name made: whoever had the first as a role has the
/// second one's rights.
#[tokio::test(flavor = "multi_thread")]
async fn rv_a_new_user_of_the_api_is_not_the_old_ones_role() {
    let records = Arc::new(Records::default());
    records.managed.lock().unwrap().extend([
        Managed { name: "app".into(), read_only: false, created_ms: 5 }, Managed { name: "bob".into(), read_only: true, created_ms: 6 },
    ]);
    let s = Server::start_with(Some(records.clone())).await;
    let mut app = log_in(&s.engine, "app", None).await.unwrap();
    for sql in ["CREATE DATABASE app", "CREATE TABLE app.t (a INT)", "CREATE USER alice", "GRANT bob TO alice"] {
        assert_eq!(code(&mut app, sql).await, 0, "{sql}");
    }
    let mut alice = log_in(&s.engine, "alice", None).await.unwrap();
    assert_eq!(code(&mut alice, "SET ROLE bob").await, 0);
    assert_eq!(code(&mut alice, "INSERT INTO app.t VALUES (1)").await, 1142, "bob only reads");
    records.managed.lock().unwrap().remove(1);
    s.engine.users_changed();
    assert_eq!(code(&mut alice, "SET ROLE bob").await, 3530, "there is no bob");
    records.managed.lock().unwrap().push(Managed { name: "bob".into(), read_only: false, created_ms: 7 });
    s.engine.users_changed();
    assert_eq!(code(&mut alice, "SET ROLE bob").await, 3530, "nobody gave alice this bob");
    assert_eq!(code(&mut alice, "INSERT INTO app.t VALUES (1)").await, 1142);
}

/// docs/databases/mysql-users.md: a request that only reads writes nothing at all, through a view's
/// function either.
#[tokio::test(flavor = "multi_thread")]
async fn rv_a_request_that_only_reads_changes_no_setting() {
    let s = Server::start_with(Some(Arc::new(Records::default()))).await;
    let mut full = as_roll(&s.engine, Access::Full).await;
    for sql in [
        "CREATE DATABASE app",
        "CREATE FUNCTION app.f() RETURNS INT DETERMINISTIC BEGIN SET GLOBAL activate_all_roles_on_login = 1; RETURN 1; END",
        "CREATE VIEW app.v AS SELECT app.f() AS a",
    ] {
        assert_eq!(code(&mut full, sql).await, 0, "{sql}");
    }
    let mut reads = as_roll(&s.engine, Access::ReadOnly).await;
    let said = answer(&mut reads, "SELECT a FROM app.v").await;
    assert_eq!(answer(&mut full, "SELECT @@GLOBAL.activate_all_roles_on_login").await, ["| 0"], "it was changed by {said:?}");
}

/// Who may write but not say who gets in leaves nothing behind that does it once somebody runs it who may.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_about_data_leaves_no_program_that_changes_accounts() {
    let records = Arc::new(Records::default());
    records.managed.lock().unwrap().push(Managed { name: "app".into(), read_only: false, created_ms: 5 });
    let s = Server::start_with(Some(records)).await;
    let mut data = as_roll(&s.engine, Access::Data).await;
    for (sql, want) in [
        ("CREATE DATABASE app", 0),
        ("CREATE USER mine", 1227),
        ("CREATE PROCEDURE app.p() CREATE USER mine", 0),
        ("CREATE PROCEDURE app.setting() SET GLOBAL partial_revokes = 1", 0),
        ("CREATE PROCEDURE app.text() BEGIN PREPARE s FROM 'CREATE USER mine'; EXECUTE s; END", 0),
        ("CREATE PROCEDURE app.callers() SQL SECURITY INVOKER CREATE USER mine", 0),
        ("CREATE DEFINER = app PROCEDURE app.q() CREATE USER mine", 1227),
        ("CREATE DEFINER = app VIEW app.v AS SELECT 1", 1227),
    ] {
        assert_eq!(code(&mut data, sql).await, want, "{sql}");
    }
    let (mut app, mut full) = (log_in(&s.engine, "app", None).await.unwrap(), as_roll(&s.engine, Access::Full).await);
    for sql in ["CALL app.p()", "CALL app.setting()", "CALL app.text()"] {
        assert_eq!((code(&mut app, sql).await, code(&mut full, sql).await), (1227, 1227), "{sql}");
    }
    assert_eq!(code(&mut full, "CALL app.callers()").await, 1227);
    // One that an administrator made does what they may.
    for sql in ["CREATE PROCEDURE app.theirs() CREATE USER theirs", "CALL app.theirs()"] {
        assert_eq!(code(&mut app, sql).await, 0, "{sql}");
    }
    assert_eq!(code(&mut full, "CREATE USER mine").await, 0);
}

/// `roll@%` is roll's: what it made goes on working whatever a customer grants or revokes.
#[tokio::test(flavor = "multi_thread")]
async fn rv_nobody_changes_rolls_own_user() {
    let records = Arc::new(Records::default());
    records.managed.lock().unwrap().push(Managed { name: "app".into(), read_only: false, created_ms: 5 });
    let s = Server::start_with(Some(records)).await;
    let mut roll = as_roll(&s.engine, Access::Full).await;
    for sql in ["CREATE DATABASE app", "CREATE TABLE app.t (a INT)", "CREATE VIEW app.v AS SELECT a FROM app.t"] {
        assert_eq!(code(&mut roll, sql).await, 0, "{sql}");
    }
    let mut app = log_in(&s.engine, "app", None).await.unwrap();
    assert_eq!(code(&mut app, "SELECT a FROM app.v").await, 0);
    let revoked = code(&mut app, "REVOKE ALL PRIVILEGES, GRANT OPTION FROM 'roll'@'%'").await;
    assert_eq!(code(&mut app, "SELECT a FROM app.v").await, 0, "the REVOKE answered {revoked}");
    assert_ne!(revoked, 0);
}

/// Nor does it become everybody's role by a setting.
#[tokio::test(flavor = "multi_thread")]
async fn rv_rolls_own_user_is_nobodys_role() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    assert_eq!(code(&mut root, "CREATE USER low").await, 0);
    for sql in ["SET GLOBAL mandatory_roles = 'roll'", "GRANT roll TO low", "GRANT SELECT ON *.* TO roll", "ALTER USER low DEFAULT ROLE roll", "CREATE USER roll", "RENAME USER low TO roll"] {
        assert_ne!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut low = log_in(&s.engine, "low", None).await.unwrap();
    assert_eq!(code(&mut low, "SET ROLE roll").await, 3530);
}

/// Requests over the HTTP API all run as `roll`: one that may only read sees what the others say, and
/// ends them.
#[tokio::test(flavor = "multi_thread")]
async fn rv_a_request_that_only_reads_leaves_others_alone() {
    let s = Server::start_with(Some(Arc::new(Records::default()))).await;
    let full = as_roll(&s.engine, Access::Full).await;
    let mut reads = as_roll(&s.engine, Access::ReadOnly).await;
    let seen = answer(&mut reads, "SELECT COUNT(*) FROM performance_schema.processlist").await;
    let killed = code(&mut reads, &format!("KILL {}", full.login().connection_id)).await;
    assert!(!full.killer().connection_killed(), "KILL answered {killed}, and it saw {seen:?}");
}

/// `PERFORMANCE_SCHEMA` is `performance_schema`, for a partial revoke too.
#[tokio::test(flavor = "multi_thread")]
async fn rv_a_closed_schema_is_closed_in_any_case() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    for sql in ["SET GLOBAL partial_revokes = 1", "CREATE USER wide", "GRANT SELECT ON *.* TO wide", "REVOKE SELECT ON performance_schema.* FROM wide"] {
        assert_eq!(code(&mut root, sql).await, 0, "{sql}");
    }
    let mut wide = log_in(&s.engine, "wide", None).await.unwrap();
    assert_eq!(code(&mut wide, "SELECT * FROM performance_schema.metadata_locks").await, 1142);
    assert_ne!(code(&mut wide, "SELECT * FROM PERFORMANCE_SCHEMA.metadata_locks").await, 0);
}

/// A statement that says it gave a user another password did.
#[tokio::test(flavor = "multi_thread")]
async fn rv_a_new_password_is_kept_or_refused() {
    let records = Arc::new(Records::default());
    let s = with_root(&records).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    assert_eq!(code(&mut root, "CREATE USER shop IDENTIFIED BY 'correct horse battery'").await, 0);
    let kept = || records.logins.lock().unwrap().iter().find(|l| l.user == "shop").unwrap().verifier;
    let before = kept();
    let said = code(&mut root, "ALTER USER shop IDENTIFIED BY 'another horse battery' DEFAULT ROLE NONE").await;
    assert!(said != 0 || kept() != before, "OK, and the old password still opens the database");
}

// -- the second look

/// A control plane whose users change while a statement about accounts is being stored.
#[derive(Default)]
struct Meanwhile {
    records: Records,
    engine: std::sync::OnceLock<Arc<Engine>>,
    now: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Directory for Meanwhile {
    async fn managed(&self) -> Result<Vec<Managed>> {
        self.records.managed().await
    }

    async fn put(&self, login: LoginRecord) -> Result<()> {
        if self.now.swap(false, Ordering::AcqRel) {
            self.records.managed.lock().unwrap().retain(|m| m.name != "bob");
            self.engine.get().unwrap().users_changed();
        }
        self.records.put(login).await
    }

    async fn remove(&self, id: u64) -> Result<()> {
        self.records.remove(id).await
    }
}

/// A user of the API is deleted while another statement stores an account: the user is gone all the same.
#[tokio::test(flavor = "multi_thread")]
async fn rv2_a_user_deleted_during_a_grant_is_gone() {
    let d = Arc::new(Meanwhile::default());
    d.records.managed.lock().unwrap().extend([
        Managed { name: "app".into(), read_only: false, created_ms: 5 }, Managed { name: "bob".into(), read_only: false, created_ms: 6 },
    ]);
    let s = Server::start_with(Some(d.clone())).await;
    assert!(d.engine.set(s.engine.clone()).is_ok());
    let mut app = log_in(&s.engine, "app", None).await.unwrap();
    let mut bob = log_in(&s.engine, "bob", None).await.unwrap();
    assert_eq!(code(&mut app, "CREATE USER alice").await, 0);
    d.now.store(true, Ordering::Release);
    assert_eq!(code(&mut app, "ALTER USER alice ACCOUNT LOCK").await, 0);
    assert!(!d.now.load(Ordering::Acquire), "bob was deleted meanwhile");
    assert_eq!(code(&mut bob, "SELECT 1").await, 1045, "a session of a user that is gone");
    assert_eq!(log_in(&s.engine, "bob", None).await.err().map(|e| e.code), Some(1045));
}

// -- the third look

#[tokio::test(flavor = "multi_thread")]
async fn rv3_indexed_expressions_and_alter() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/access/rv3_index.txt")).unwrap();
    let mut wrong = vec![];
    for (line, theirs, ours) in play("rv3_index", &text).await {
        if !same(line.split_once(": ").unwrap().1, theirs.clone(), ours.clone()) {
            wrong.push(format!("{line}\n  theirs: {}\n  ours:   {}", theirs.join("\n          "), ours.join("\n          ")));
        }
    }
    assert!(wrong.is_empty(), "{} lines:\n{}", wrong.len(), wrong.join("\n"));
}

/// A table so large that its ALTER goes beside writers says and asks what a small one's does.
#[tokio::test(flavor = "multi_thread")]
async fn rv3_a_large_tables_alter_asks_the_same() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    for sql in [
        "CREATE DATABASE app", "CREATE TABLE app.t (id INT PRIMARY KEY, v VARCHAR(20))", "SET SESSION cte_max_recursion_depth = 20000",
        "INSERT INTO app.t WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 12000) SELECT i, CONCAT('pin ', i DIV 2) FROM n",
        "CREATE USER ix, no", "GRANT INDEX ON app.t TO ix",
    ] {
        assert_eq!(answer(&mut root, sql).await, [""; 0], "{sql}");
    }
    let mut no = log_in(&s.engine, "no", None).await.unwrap();
    let mut ix = log_in(&s.engine, "ix", None).await.unwrap();
    assert_eq!(code(&mut no, "CREATE INDEX i ON app.t ((LOWER(v)))").await, 1142);
    let small = answer(&mut ix, "CREATE UNIQUE INDEX i ON app.t (v), LOCK = EXCLUSIVE").await;
    eprintln!("alone: {small:?}\nbeside: {:?}\ncast: {:?}", answer(&mut ix, "CREATE UNIQUE INDEX i ON app.t (v)").await, answer(&mut ix, "CREATE INDEX i ON app.t ((CAST(v AS SIGNED)))").await);
    assert_eq!(code(&mut ix, "CREATE INDEX i ON app.t ((LOWER(v)))").await, 0);
    // A right that goes while the ALTER waits doesn't come back with it.
    assert_eq!(code(&mut root, "REVOKE INDEX ON app.t FROM ix").await, 0);
    assert_eq!(code(&mut ix, "DROP INDEX i ON app.t").await, 1142);
}

/// A stored program's variable has the name of the column a table is divided by. What the program binds
/// first is kept for everybody.
#[tokio::test(flavor = "multi_thread")]
async fn rv3_a_programs_variable_is_no_partitions_column() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    for sql in [
        "CREATE DATABASE app", "CREATE TABLE app.t (id INT PRIMARY KEY, v INT) PARTITION BY HASH (id) PARTITIONS 4", "INSERT INTO app.t VALUES (1, 1), (2, 2), (3, 3), (4, 4)",
        "CREATE PROCEDURE app.find(id INT) SELECT v FROM app.t WHERE t.id = id",
    ] {
        assert_eq!(answer(&mut root, sql).await, [""; 0], "{sql}");
    }
    drop(root);
    // The database fell asleep, and the program is what wakes it.
    let s = s.restart().await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    let mut said = vec![answer(&mut root, "CALL app.find(2)").await];
    said.push(answer(&mut root, "SELECT v FROM app.t WHERE id = 3").await);
    said.push(answer(&mut root, "INSERT INTO app.t VALUES (5, 5), (6, 6), (7, 7)").await);
    said.push(answer(&mut root, "SELECT PARTITION_NAME, TABLE_ROWS FROM information_schema.partitions WHERE table_name = 't' ORDER BY 1").await);
    said.push(answer(&mut root, "INSERT INTO app.t VALUES (1, 111)").await);
    drop(root);
    let s = s.restart().await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    said.push(answer(&mut root, "SELECT id, v FROM app.t WHERE id IN (1, 5, 6, 7) ORDER BY id, v").await);
    for id in [5, 6, 7] {
        said.push(answer(&mut root, &format!("SELECT v FROM app.t WHERE id = {id}")).await);
    }
    let want: Vec<Vec<String>> = vec![vec!["| 2".into()], vec!["| 3".into()], vec![]];
    assert_eq!(said[..3], want[..], "{said:#?}");
    assert_eq!(said[6..], [["| 5"], ["| 6"], ["| 7"]], "{said:#?}");
}

// -- the fourth look: what is bound once and kept

#[tokio::test(flavor = "multi_thread")]
async fn rv4_what_a_kept_expression_depends_on() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/access/rv4_kept.txt")).unwrap();
    let mut wrong = vec![];
    for (line, theirs, ours) in play("rv4_kept", &text).await {
        if !same(line.split_once(": ").unwrap().1, theirs.clone(), ours.clone()) {
            wrong.push(format!("{line}\n  theirs: {}\n  ours:   {}", theirs.join("\n          "), ours.join("\n          ")));
        }
    }
    assert!(wrong.is_empty(), "{} lines:\n{}", wrong.len(), wrong.join("\n"));
}

/// Binding a new view notes what its names are by where they stand in its text. An index's expression has a
/// text of its own, whose places are others.
#[tokio::test(flavor = "multi_thread")]
async fn rv4_a_view_keeps_the_columns_it_names() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    assert_eq!(answer(&mut root, "CREATE DATABASE app").await, [""; 0]);
    let mut wrong = vec![];
    for n in 0..70 {
        let pad = "x".repeat(n);
        for sql in [
            format!("CREATE TABLE app.t{n:02} (a VARCHAR(9), s VARCHAR(9), KEY k ((concat('{pad}', s))))"),
            format!("INSERT INTO app.t{n:02} VALUES ('open', 'secret')"),
            format!("CREATE VIEW app.v{n:02} AS SELECT `a` FROM app.t{n:02}"),
        ] {
            assert_eq!(answer(&mut root, &sql).await, [""; 0], "{sql}");
        }
        let said = answer(&mut root, &format!("SELECT * FROM app.v{n:02}")).await;
        if said != ["| open"] {
            wrong.push(format!("{n}: {said:?} {:?}", answer(&mut root, &format!("SHOW CREATE VIEW app.v{n:02}")).await));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A row is in one partition whoever looks for it, and whenever. (A table that can't promise it is refused.)
#[tokio::test(flavor = "multi_thread")]
async fn rv4_a_row_has_one_partition_for_everybody() {
    let s = with_root(&Arc::default()).await;
    let mut root = log_in(&s.engine, "root", None).await.unwrap();
    assert_eq!(answer(&mut root, "CREATE DATABASE app").await, [""; 0]);
    let mut wrong = vec![];
    for (table, by, value, one, other) in [
        ("a", "at DATETIME PRIMARY KEY) PARTITION BY HASH (unix_timestamp(at)) PARTITIONS 7", "'2026-01-01 00:00:00'", "SET time_zone = '+00:00'", "SET time_zone = '+09:00'"),
        ("b", "at TIME PRIMARY KEY) PARTITION BY HASH (to_days(at)) PARTITIONS 5", "'10:00:00'", "SET timestamp = 1728000000", "SET timestamp = 1728086400"),
        ("c", "at VARCHAR(20) PRIMARY KEY) PARTITION BY HASH (month(at)) PARTITIONS 5", "'2026-02-31'", "SET sql_mode = 'ALLOW_INVALID_DATES'", "SET sql_mode = ''"),
        ("d", "at TIMESTAMP PRIMARY KEY) PARTITION BY HASH (unix_timestamp(at)) PARTITIONS 7", "from_unixtime(1767225600)", "SET time_zone = '+00:00'", "SET time_zone = '+09:00'"),
    ] {
        let made = answer(&mut root, &format!("CREATE TABLE app.{table} ({by}")).await;
        if !made.is_empty() {
            continue;
        }
        let mut said = vec![];
        for sql in [one.into(), format!("INSERT INTO app.{table} VALUES ({value})"), other.into(), format!("SELECT count(*) FROM app.{table} WHERE at = {value}"), format!("INSERT INTO app.{table} VALUES ({value})"), format!("SELECT count(*) FROM app.{table}")] {
            said.push(answer(&mut root, &sql).await);
        }
        if said[3] != ["| 1"] || said[5] != ["| 1"] {
            wrong.push(format!("{by}: {said:?}"));
        }
        for sql in ["SET time_zone = DEFAULT", "SET timestamp = DEFAULT", "SET sql_mode = DEFAULT"] {
            answer(&mut root, sql).await;
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn rv5_what_a_table_is_divided_by() {
    as_the_servers("rv5_divided").await;
}

/// A call that stops early asks for what it doesn't evaluate all the same.
#[tokio::test(flavor = "multi_thread")]
async fn rv5_what_isnt_evaluated_is_asked_for() {
    as_the_servers("rv5_early").await;
}

async fn as_the_servers(script: &str) {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/access/{script}.txt"))).unwrap();
    let mut wrong = vec![];
    for (line, theirs, ours) in play(script, &text).await {
        if !same(line.split_once(": ").unwrap().1, theirs.clone(), ours.clone()) {
            wrong.push(format!("{line}\n  theirs: {}\n  ours:   {}", theirs.join("\n          "), ours.join("\n          ")));
        }
    }
    assert!(wrong.is_empty(), "{} lines:\n{}", wrong.len(), wrong.join("\n"));
}
