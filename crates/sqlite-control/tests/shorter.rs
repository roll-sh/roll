//! History that is shortened because an account stores too much (tenant-control/src/history.rs; from a review, rv-log).
//! What is cut is gone for good, so it has to be cut only where that helps, and to come to an end again.

mod common;

sqlite_worker::test_worker!();

use common::{Node, Shared};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tenant_control::{Allowance, Cuts, DAY_MS, Engine as _, Limits, Payer};

/// A node, whose databases one account pays for, on a plan that can be changed.
struct World {
    n: Node,
    account: Arc<Mutex<&'static str>>,
    limits: Arc<Mutex<Option<Limits>>>,
    _shared: Shared,
}

const SMALL: (i64, i64, i64) = (1_000, 400_000, 3);
const LARGE: (i64, i64, i64) = (1_000, 100_000_000, 10);

fn plan(l: (i64, i64, i64)) -> Option<Limits> {
    Some(Limits::new(l.0, l.1, l.2))
}

impl World {
    async fn new(name: &str, limits: (i64, i64, i64)) -> World {
        let mut shared = Shared::new(name);
        shared.log.quarantine = Duration::from_secs(2);
        let n = shared.node("test").await;
        let (account, limits) = (Arc::new(Mutex::new("usr_a")), Arc::new(Mutex::new(plan(limits))));
        let (a, l) = (account.clone(), limits.clone());
        // (Only the first account has a limit.)
        n.sqlite.control.allowances(Box::new(move |of| {
            let account = match of {
                tenant_control::For::Account(a) => a.to_string(),
                _ => a.lock().to_string(),
            };
            let limits = if account == "usr_a" { *l.lock() } else { None };
            Ok(Some(Allowance { account, plan: "free".into(), limits, capped: false }))
        }));
        let a = account.clone();
        n.sqlite.control.paid_by(Box::new(move |_| Ok(Some(Payer { account: a.lock().to_string(), percent: 100 }))));
        // (All history here is minutes old at most.)
        n.sqlite.control.cut_history(Some(Cuts { grace_ms: 0, reach: vec![0] }));
        World { n, account, limits, _shared: shared }
    }

    async fn sql(&self, id: &str, sql: &str) {
        self.n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": sql })).await;
    }

    /// A database with a value of `bytes`, written `times` over, and closed after each.
    async fn database(&self, name: &str, bytes: usize, times: usize) -> String {
        let id = self.n.ok("POST", "/v1/sqlite/databases", json!({ "name": name })).await["id"].as_str().unwrap().to_string();
        self.sql(&id, "CREATE TABLE t (a)").await;
        self.sql(&id, &format!("INSERT INTO t VALUES (randomblob({bytes}))")).await;
        for _ in 0..times {
            self.sql(&id, &format!("UPDATE t SET a = randomblob({bytes})")).await;
            self.n.sqlite.engine.close(&id).await.unwrap();
            self.n.sqlite.control.usage.flush().await;
        }
        id
    }

    async fn history(&self, id: &str) -> Value {
        self.n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await["history_ms"].clone()
    }

    async fn oldest(&self, id: &str) -> i64 {
        let c = &self.n.sqlite.control;
        c.restorable_from_ms(&c.catalog.live(id).unwrap()).await.unwrap()
    }

    /// Some hours of housekeeping, in which nothing is used.
    async fn hours(&self, n: usize) {
        let c = &self.n.sqlite.control;
        for _ in 0..n {
            tokio::time::sleep(Duration::from_millis(700)).await;
            c.catalog.sql().execute("UPDATE databases SET last_used_ms = 1", ()).unwrap();
            c.catalog.sql().execute("DELETE FROM jobs WHERE name = 'garbage'", ()).unwrap();
            c.housekeeping().await.unwrap();
        }
    }

    fn crowded(&self) -> i64 {
        self.n.sqlite.control.catalog.sql().query_row("SELECT COUNT(*) FROM crowded", (), |r| r.get(0)).unwrap()
    }
}

/// (That the others fail for what they say: with nothing else going on it does come back.)
#[tokio::test(flavor = "multi_thread")]
async fn it_comes_back_when_there_is_room() {
    let w = World::new("shorter_back", SMALL).await;
    let id = w.database("a", 200_000, 8).await;
    w.n.sqlite.control.housekeeping().await.unwrap();
    assert_eq!(w.history(&id).await, 0);
    w.hours(8).await;
    assert_eq!((w.crowded(), w.history(&id).await), (0, Value::Null));
}

/// It goes to an account that has no limit at all.
#[tokio::test(flavor = "multi_thread")]
async fn it_comes_back_when_another_account_pays() {
    let w = World::new("shorter_moved", SMALL).await;
    let id = w.database("a", 200_000, 8).await;
    w.n.sqlite.control.housekeeping().await.unwrap();
    assert_eq!(w.history(&id).await, 0);
    *w.account.lock() = "usr_b";
    w.n.sqlite.control.find_payer(&id).unwrap();
    w.hours(8).await;
    assert_eq!((w.crowded(), w.history(&id).await), (0, Value::Null), "the account it left, and what is left of its history");
}

/// It isn't one of its account's 500 largest any more, once its history is gone.
#[tokio::test(flavor = "multi_thread")]
async fn it_comes_back_to_a_small_one_of_many() {
    let w = World::new("shorter_many", SMALL).await;
    let id = w.database("a", 200_000, 8).await;
    w.n.sqlite.control.housekeeping().await.unwrap();
    assert_eq!(w.history(&id).await, 0);
    // (Rows only: a database that isn't there weighs nothing, and only what the catalog says of them puts them first.)
    let sql = w.n.sqlite.control.catalog.sql();
    for i in 0..500 {
        let other = format!("sq-other-{i:03}");
        sql.execute(
            "INSERT INTO databases (id, name, region, tenant, history_days, protected, size_bytes, created_ms, account) VALUES (?1, ?1, 'local', 'sqlite/' || ?1, 7, 0, 0, 1, 'usr_a')",
            [&other],
        )
        .unwrap();
        sql.execute("INSERT INTO usage_days (id, day, queries, rows_read, rows_written, commits, wakes, stored_bytes) VALUES (?1, 1, 0, 0, 0, 0, 0, 1000000000)", [&other]).unwrap();
    }
    w.hours(8).await;
    assert_eq!((w.crowded(), w.history(&id).await), (0, Value::Null), "crowded accounts, and what is left of its history");
}

/// An account is on a small plan for a few hours: its subscription ended, and it subscribes again.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_ended_for_some_hours_costs_no_history() {
    let w = World::new("shorter_plan", LARGE).await;
    w.n.sqlite.control.cut_history(Some(Cuts { reach: vec![0], ..Cuts::proposed() }));
    let id = w.database("a", 200_000, 8).await;
    let before = w.oldest(&id).await;
    *w.limits.lock() = plan(SMALL);
    // (What its next use says, when a minute is over.)
    w.n.sqlite.control.catalog.sql().execute("INSERT INTO crowded (account) VALUES ('usr_a')", ()).unwrap();
    w.hours(3).await;
    // Its page has said since the first of them what would come, and when.
    let shorter = w.n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await["shorter"].clone();
    let in_ms = shorter["from_ms"].as_i64().unwrap() - common::now_ms();
    assert!(shorter["history_ms"] == 0 && (6 * DAY_MS..7 * DAY_MS).contains(&in_ms), "{shorter}");
    *w.limits.lock() = plan(LARGE);
    w.hours(3).await;
    let d = w.n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await;
    assert_eq!((&d["history_ms"], &d["shorter"], w.crowded()), (&Value::Null, &Value::Null, 0));
    let after = w.oldest(&id).await;
    assert_eq!(after, before, "it goes back {} ms less", after - before);
}

/// What is in the trash is past the bound alone, so that no shorter history gets the account below it.
#[tokio::test(flavor = "multi_thread")]
async fn history_is_not_cut_where_that_does_not_help() {
    let w = World::new("shorter_trash", LARGE).await;
    let gone = w.database("gone", 2_000_000, 2).await;
    let id = w.database("a", 50_000, 4).await;
    w.n.ok("DELETE", &format!("/v1/sqlite/databases/{gone}"), Value::Null).await;
    let (before, of_gone) = (w.oldest(&id).await, w.n.sqlite.control.catalog.find(&gone).unwrap().unwrap());
    let oldest_gone = w.n.sqlite.control.restorable_from_ms(&of_gone).await.unwrap();
    *w.limits.lock() = plan(SMALL);
    w.n.sqlite.control.catalog.sql().execute("INSERT INTO crowded (account) VALUES ('usr_a')", ()).unwrap();
    w.hours(4).await;
    let held = w.n.sqlite.control.catalog.held("usr_a").unwrap();
    let now_gone = w.n.sqlite.control.restorable_from_ms(&of_gone).await.unwrap();
    assert_eq!(now_gone, oldest_gone, "the deleted one");
    assert!(held.bare_bytes > 1_200_000 && w.crowded() == 1, "{held:?}");
    let after = w.oldest(&id).await;
    assert_eq!(after, before, "the one that is there goes back {} ms less, and the account is as full as before", after - before);
}

/// The last day stays, whatever its account stores. Nothing new is made then.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_day_always_stays() {
    let w = World::new("shorter_day", SMALL).await;
    w.n.sqlite.control.cut_history(Some(Cuts { grace_ms: 0, ..Cuts::proposed() }));
    let id = w.database("a", 200_000, 8).await;
    let before = w.oldest(&id).await;
    w.hours(4).await;
    assert_eq!((w.oldest(&id).await, w.history(&id).await, w.crowded()), (before, Value::Null, 1));
    assert_eq!(w.n.call("POST", "/v1/sqlite/databases", json!({ "name": "b" })).await.0, 409);
    w.sql(&id, "UPDATE t SET a = randomblob(200000)").await;
}

/// A run that ended between its two writes is put right by the next, whichever of them is missing. And what is asked for
/// meanwhile is what it has in the end.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_run_left_half_done_is_put_right() {
    let w = World::new("shorter_half", SMALL).await;
    let c = &w.n.sqlite.control;
    let id = w.database("a", 200_000, 8).await;
    let has = async || c.log.weigh(&format!("sqlite/{id}"), &[]).await.unwrap().0.as_millis() as i64;
    let says = |history_ms: Option<i64>| c.catalog.sql().execute("UPDATE databases SET history_ms = ?1", [history_ms]).unwrap();
    // Said, and not done.
    says(Some(0));
    assert_eq!(has().await, 7 * DAY_MS);
    c.housekeeping().await.unwrap();
    assert_eq!((has().await, w.history(&id).await), (0, json!(0)));
    w.n.ok("PATCH", &format!("/v1/sqlite/databases/{id}"), json!({ "history_days": 2 })).await;
    assert_eq!(has().await, 0, "no longer than there is room for");
    w.hours(8).await;
    assert_eq!((has().await, w.history(&id).await, w.crowded()), (2 * DAY_MS, Value::Null, 0));
    // It keeps everything again, and that isn't said yet.
    says(Some(0));
    c.housekeeping().await.unwrap();
    assert_eq!((has().await, w.history(&id).await), (2 * DAY_MS, Value::Null));
}

/// (Review rv-log, b885bf4e15.) The trash alone is past the bound for more than a week, so nothing is to be cut and nothing is said. Then it is
/// gone, and a shorter history helps: the week in which its people can do something about it begins now.
#[tokio::test(flavor = "multi_thread")]
async fn the_week_begins_when_it_is_said() {
    let w = World::new("shorter_week", LARGE).await;
    w.n.sqlite.control.cut_history(Some(Cuts { reach: vec![0], ..Cuts::proposed() }));
    let gone = w.database("gone", 2_000_000, 2).await;
    let id = w.database("a", 200_000, 8).await;
    w.n.ok("DELETE", &format!("/v1/sqlite/databases/{gone}"), Value::Null).await;
    let before = w.oldest(&id).await;
    *w.limits.lock() = plan(SMALL);
    let sql = w.n.sqlite.control.catalog.sql();
    sql.execute("INSERT INTO crowded (account) VALUES ('usr_a')", ()).unwrap();
    w.hours(2).await;
    let shorter = async || w.n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await["shorter"].clone();
    assert_eq!((shorter().await, w.crowded()), (Value::Null, 1), "nothing is said while nothing would help");
    // Eight days later the trash is emptied.
    sql.execute("UPDATE crowded SET since_ms = since_ms - 8 * 86400000", ()).unwrap();
    sql.execute("UPDATE databases SET purge_ms = 1 WHERE id = ?1", [&gone]).unwrap();
    w.hours(1).await;
    let said = shorter().await;
    w.hours(2).await;
    let after = w.oldest(&id).await;
    assert_eq!((after - before, w.history(&id).await), (0, Value::Null), "it goes back less, and what was said of that before is {said}");
}

/// (Review rv-log, b885bf4e15.) Every state of its history has a branch, which needs its objects: without the history the account stores as much.
#[tokio::test(flavor = "multi_thread")]
async fn history_that_branches_keep_is_not_cut_in_vain() {
    let w = World::new("shorter_branches", LARGE).await;
    let id = w.database("a", 200_000, 0).await;
    for i in 0..8 {
        w.sql(&id, "UPDATE t SET a = randomblob(200000)").await;
        w.n.sqlite.engine.close(&id).await.unwrap();
        w.n.ok("POST", &format!("/v1/sqlite/databases/{id}/branches"), json!({ "name": format!("b{i}") })).await;
    }
    w.n.sqlite.control.usage.flush().await;
    let held = || w.n.sqlite.control.catalog.held("usr_a").unwrap();
    let (before, was) = (w.oldest(&id).await, held());
    *w.limits.lock() = plan(SMALL);
    w.n.sqlite.control.catalog.sql().execute("INSERT INTO crowded (account) VALUES ('usr_a')", ()).unwrap();
    for _ in 0..4 {
        w.hours(3).await;
        println!("{:?}, {} ms less, crowded {}", held(), w.oldest(&id).await - before, w.crowded());
    }
    let (after, is) = (w.oldest(&id).await, held());
    assert!(after == before || is.all_bytes < 1_200_000, "it goes back {} ms less, and the account stores {} bytes, before {}", after - before, is.all_bytes, was.all_bytes);
}

/// (Review rv-log, b885bf4e15.) A restore reads the database, makes the copy, and swaps the two. If its history is cut while the copy is made, what
/// was before goes to the trash with a short history, which nobody knows of any more.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_before_a_restore_keeps_its_history_in_the_trash() {
    let w = World::new("shorter_restore", SMALL).await;
    let c = &w.n.sqlite.control;
    // (In the place of the copy, which is in the trash too until the swap.)
    let copy = w.database("copy", 1_000, 1).await;
    let id = w.database("a", 200_000, 8).await;
    w.n.ok("DELETE", &format!("/v1/sqlite/databases/{copy}"), Value::Null).await;
    let (d, copy) = (c.catalog.live(&id).unwrap(), c.catalog.find(&copy).unwrap().unwrap());
    let has = async || c.log.weigh(&d.tenant, &[]).await.unwrap().0.as_millis() as i64;
    assert_eq!((d.history_ms, has().await), (None, 7 * DAY_MS));
    c.housekeeping().await.unwrap();
    assert_eq!((w.history(&id).await, has().await), (json!(0), 0), "it is cut meanwhile");
    assert!(c.catalog.swap(&d, &copy).unwrap());
    w.hours(4).await;
    let trash = c.catalog.find(&copy.id).unwrap().unwrap();
    assert_eq!((&trash.tenant, trash.deleted_ms.is_some()), (&d.tenant, true));
    assert_eq!((has().await, trash.history_ms), (7 * DAY_MS, None), "what its manifest keeps, and what the catalog says of it");
}
