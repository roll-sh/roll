//! Reviewer rv-access: the way round the privileges. `tests/access/rv_*.txt` has what a real 8.4.13
//! answered; the tests under it are about what only roll has.

use super::*;

async fn compare(name: &str) {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/access/{name}.txt"))).unwrap();
    let mut wrong = vec![];
    for (line, theirs, ours) in play(name, &text).await {
        if !same(line.split_once(": ").unwrap().1, theirs.clone(), ours.clone()) {
            wrong.push(format!("{line}\n  theirs: {}\n  ours:   {}", theirs.join("\n          "), ours.join("\n          ")));
        }
    }
    assert!(wrong.is_empty(), "{} lines:\n{}", wrong.len(), wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_a_name_is_looked_up_once() {
    compare("rv_names").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_a_temporary_table_opens_nothing() {
    compare("rv_temp").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_a_triggers_definer_needs_the_table() {
    compare("rv_triggers").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_columns_that_arent_ones_own() {
    compare("rv_columns").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_giving_and_taking() {
    compare("rv_grants").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_definers_and_closed_schemas() {
    compare("rv_definer").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_functions_in_a_tables_definition() {
    compare("rv_funcs").await
}

#[tokio::test(flavor = "multi_thread")]
async fn rv_patterns_texts_and_defaults() {
    compare("rv_more").await
}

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
