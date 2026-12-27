//! Review rv-log (2dac034be5): history that is shortened because an account stores too much (tenant-control/src/history.rs).
//! What is cut is gone for good, so it has to be cut only where that helps, and to come to an end again.

mod common;

sqlite_worker::test_worker!();

use common::{Node, Shared};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tenant_control::{Allowance, Engine as _, Limits, Payer};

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
    let id = w.database("a", 200_000, 8).await;
    let before = w.oldest(&id).await;
    *w.limits.lock() = plan(SMALL);
    // (What its next use says, when a minute is over.)
    w.n.sqlite.control.catalog.sql().execute("INSERT INTO crowded (account) VALUES ('usr_a')", ()).unwrap();
    w.hours(3).await;
    *w.limits.lock() = plan(LARGE);
    w.hours(3).await;
    assert_eq!(w.history(&id).await, Value::Null);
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
    println!("{held:?}; the deleted one goes back {} ms less", now_gone - oldest_gone);
    assert!(held.bare_bytes > 1_200_000 && w.crowded() == 1, "{held:?}");
    let after = w.oldest(&id).await;
    assert_eq!(after, before, "the one that is there goes back {} ms less, and the account is as full as before", after - before);
}
