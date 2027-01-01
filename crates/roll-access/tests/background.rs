//! What roll-access does by itself beside the requests: both share a few database connections (`ROLL_SYSTEM_DB_CONNECTIONS`).

use code_sql::{Db, PgOptions, Target, Value};
use roll_access::{Access, Config, Resolvers};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SINCE: i64 = 1_000_000;

fn access(db: &Db) -> Arc<Access> {
    Access::with_db(db.clone(), Config::default(), Resolvers::default()).unwrap()
}

/// `n` requests of `busy`, many in the same millisecond, and some that don't count: (what, how many, the last).
fn requests(db: &Db, n: i64) -> HashMap<(String, Option<String>), (i64, i64)> {
    let mut want: HashMap<(String, Option<String>), (i64, i64)> = HashMap::new();
    let mut rows = Vec::new();
    for i in 0..n {
        // 1,500 at one moment, more than are read at once; and then a few a millisecond.
        let at = SINCE - 3 + if i < 1500 { 5 } else { i / 7 };
        let (action, resource) = (if i % 3 == 0 { "write" } else { "read" }, (i % 11 != 0).then(|| format!("acme/{}", i % 40)));
        let decision = if i % 13 == 0 { "deny" } else { "allow" };
        let grant = if i % 17 == 0 { "other" } else { "busy" };
        if at >= SINCE && decision == "allow" && grant == "busy" {
            let its = want.entry((action.into(), resource.clone())).or_default();
            *its = (its.0 + 1, its.1.max(at));
        }
        rows.push([
            Value::Text(format!("aud_{i}")),
            Value::Int(at),
            Value::Text(grant.into()),
            Value::Text(action.into()),
            resource.map_or(Value::Null, Value::Text),
            Value::Text(decision.into()),
        ]);
    }
    for some in rows.chunks(500) {
        let marks = vec!["(?, ?, ?, 'token', 'GET', '/v1/x', 'code', ?, ?, ?, 200, 1)"; some.len()].join(", ");
        let args: Vec<Value> = some.iter().flatten().cloned().collect();
        db.write(|c| c.execute(&format!("INSERT INTO audit (id, at, grant_id, source, method, route, product, action, resource, decision, status, duration_ms) VALUES {marks}"), args.as_slice())).unwrap();
    }
    want
}

/// A pool of its own on the tests' Postgres, if there is one.
fn postgres(name: &str, max_connections: usize) -> Option<Db> {
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty())?;
    Some(Db::connect(&url, &format!("t_access_{name}_{}", std::process::id()), PgOptions { max_connections, ..Default::default() }).unwrap())
}

fn gone(db: &Db) {
    let schema = db.pg_schema().unwrap().to_string();
    db.write(|c| c.execute_batch(&format!("DROP SCHEMA {schema} CASCADE"))).unwrap();
}

/// Read a piece at a time, it's the same as all at once: nothing is counted twice or left out.
#[test]
fn what_a_token_did_is_counted_in_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_or_test(&Target::Sqlite(dir.path().join("access.db")), "access").unwrap();
    let a = access(&db);
    let want = requests(&db, 9_000);
    let used = a.store.used("busy", SINCE).unwrap();
    assert!(used.is_sorted_by(|a, b| a.count >= b.count), "the most used first");
    let got: HashMap<_, _> = used.into_iter().map(|u| ((serde_json::to_value(u.action).unwrap().as_str().unwrap().to_string(), u.resource), (u.count, u.last_at))).collect();
    assert_eq!(got, want);
    assert!(a.store.used("nobody", SINCE).unwrap().is_empty());
}

/// With a single connection, requests get it between two pieces.
#[test]
fn requests_get_the_connection_between_two_pieces() {
    let Some(db) = postgres("pieces", 1) else { return };
    let a = access(&db);
    requests(&db, 40_000);
    let served = std::thread::scope(|s| {
        let counts = s.spawn(|| a.store.used("busy", SINCE).unwrap());
        let mut served = 0;
        while !counts.is_finished() {
            db.query_row("SELECT 1", (), |r| r.get::<_, i64>(0)).unwrap();
            served += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        served
    });
    gone(&db);
    assert!(served >= 8, "{served} requests were served meanwhile");
}

/// However much of it there is and however long it takes: one connection is for requests.
#[tokio::test(flavor = "multi_thread")]
async fn what_runs_by_itself_leaves_a_connection_to_requests() {
    let Some(db) = postgres("turns", 2) else { return };
    let a = access(&db);
    let slow = |secs: f64| {
        let db = db.clone();
        move || db.query_row(&format!("SELECT 1 FROM pg_sleep({secs})"), (), |r| r.get::<_, i64>(0)).unwrap()
    };
    // (Both are open before: that takes a while on a slow machine.)
    let (one, two) = (tokio::task::spawn_blocking(slow(0.3)), tokio::task::spawn_blocking(slow(0.3)));
    one.await.unwrap();
    two.await.unwrap();
    let work: Vec<_> = (0..4)
        .map(|_| {
            let (a, f) = (a.clone(), slow(1.0));
            tokio::spawn(async move { a.in_background(move |_| Ok(f())).await.unwrap() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut longest = Duration::ZERO;
    while !work.iter().all(|w| w.is_finished()) {
        let began = Instant::now();
        tokio::task::spawn_blocking(slow(0.0)).await.unwrap();
        longest = longest.max(began.elapsed());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    gone(&db);
    assert!(longest < Duration::from_millis(700), "a request waited {longest:?}");
}
