//! rv-worker's fifth look: each test says what should hold, and fails where it doesn't. (The earlier ones are in `bounds.rs`.)

mod common;

use serde_json::{Value as J, json};
use std::net::SocketAddr;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

sqlite_worker::test_worker!();

async fn post(at: SocketAddr, path: &str, body: J) -> (u16, J) {
    post_as("full", at, path, body).await
}

async fn post_as(token: &str, at: SocketAddr, path: &str, body: J) -> (u16, J) {
    let r = reqwest::Client::new().post(format!("http://{at}{path}")).bearer_auth(token).body(body.to_string()).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(J::Null))
}

fn execute(sql: &str) -> J {
    json!({ "type": "execute", "stmt": { "sql": sql } })
}

async fn pipeline(at: SocketAddr, baton: &J, sql: &[&str]) -> (u16, J) {
    post(at, "/v3/pipeline", json!({ "baton": baton, "requests": sql.iter().map(|s| execute(s)).collect::<Vec<_>>() })).await
}

/// The first value that a statement answers, on a connection of anybody's.
async fn one(at: SocketAddr, sql: &str) -> J {
    let (status, a) = post(at, "/query", json!({ "sql": sql })).await;
    assert_eq!(status, 200, "{sql}: {a}");
    a["results"][0]["rows"][0][0].clone()
}

/// A. What a stream read is told only under the lease it was read under, also if it gave its connection back in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_breaks_off_does_not_end_the_lease_check() {
    let (node, at) = common::start(|c| c.answer_bytes = 64 << 10).await;
    one(at, "SELECT 1").await;
    pipeline(at, &J::Null, &["CREATE TABLE t(n)"]).await;
    // (A second of work, and then more answers than there is room for: the stream gives its connection back.)
    let slow = json!({ "stmt": { "sql": "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 4000000) SELECT count(*) FROM s" } });
    let steps: Vec<J> = std::iter::once(slow).chain((0..1000).map(|_| json!({ "stmt": { "sql": "SELECT 1" } }))).collect();
    for breaks in [false, true] {
        node.a.lease.store(1, Relaxed);
        let steps = if breaks { &steps[..] } else { &steps[..1] };
        let request = json!({ "baton": null, "requests": [execute("SELECT count(*) FROM t"), { "type": "batch", "batch": { "steps": steps } }, { "type": "close" }] });
        let (answer, ()) = tokio::join!(post(at, "/v3/pipeline", request), async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            // Another node had the database in between, and may have changed it.
            node.a.lease.store(2, Relaxed);
        });
        println!("lease: the batch breaks off: {breaks}: {} {}", answer.0, answer.1.to_string().chars().take(230).collect::<String>());
        assert_eq!(answer.0, 500, "breaks off: {breaks}");
    }
}

/// B. Whoever sends a baton again that was used gets a stream beside the first, which keeps its transaction; one from within a
/// transaction is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_used_baton_leaves_its_stream_alone() {
    let (_node, at) = common::start(|_| {}).await;
    pipeline(at, &J::Null, &["CREATE TABLE t(n)"]).await;
    let (_, first) = pipeline(at, &J::Null, &["SELECT 1"]).await;
    let (_, second) = pipeline(at, &first["baton"], &["BEGIN", "INSERT INTO t VALUES (1)"]).await;
    let (status, a) = pipeline(at, &first["baton"], &["SELECT count(*) FROM t", "ROLLBACK"]).await;
    println!("baton: used again: {status} {a}");
    assert_eq!((status, &a["results"][0]["response"]["result"]["rows"][0][0]["value"], &a["results"][1]["type"]), (200, &json!("0"), &json!("error")));
    let (_, third) = pipeline(at, &second["baton"], &["INSERT INTO t VALUES (2)"]).await;
    assert_eq!(pipeline(at, &second["baton"], &["INSERT INTO t VALUES (3)"]).await.0, 400);
    assert_eq!(pipeline(at, &third["baton"], &["COMMIT"]).await.1["results"][0]["type"], "ok");
    assert_eq!(one(at, "SELECT group_concat(n) FROM t").await, "1,2");
}

/// C. No setting reaches the next user of a connection, or is lost with a stream without a word.
#[tokio::test(flavor = "multi_thread")]
async fn settings_stay_with_who_made_them() {
    let mut wrong = vec![];
    // On a pooled connection.
    let (_node, at) = common::start(|_| {}).await;
    one(at, "PRAGMA encoding").await;
    post(at, "/query", json!({ "sql": "PRAGMA encoding = 'UTF-16le'" })).await;
    post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await;
    let encoding = one(at, "PRAGMA encoding").await;
    println!("settings: one client's encoding, then another's first table: {encoding}");
    if encoding != "UTF-8" {
        wrong.push("encoding, pooled");
    }
    let (_node, at) = common::start(|_| {}).await;
    post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await;
    post(at, "/query", json!({ "sql": "PRAGMA auto_vacuum = FULL" })).await;
    post(at, "/query", json!({ "sql": "VACUUM" })).await;
    let auto = one(at, "PRAGMA auto_vacuum").await;
    println!("settings: one client's auto_vacuum, then another's VACUUM: {auto}");
    if auto != 0 {
        wrong.push("auto_vacuum, pooled");
    }
    // Of a token that may only read, on a connection that one with all rights has next.
    let (_node, at) = common::start(|_| {}).await;
    one(at, "PRAGMA encoding").await;
    let (status, a) = post_as("reader", at, "/query", json!({ "sql": "PRAGMA encoding = 'UTF-16le'" })).await;
    println!("settings: a reader sets the encoding: {status} {a}");
    post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await;
    let encoding = one(at, "PRAGMA encoding").await;
    let (status, a) = post_as("reader", at, "/query", json!({ "sql": "PRAGMA auto_vacuum = FULL" })).await;
    println!("settings: a reader sets auto_vacuum: {status} {a}");
    post(at, "/query", json!({ "sql": "VACUUM" })).await;
    let auto = one(at, "PRAGMA auto_vacuum").await;
    println!("settings: after a reader: encoding {encoding}, auto_vacuum {auto}");
    if encoding != "UTF-8" || auto != 0 {
        wrong.push("a reader's");
    }
    // On a stream that was idle.
    let (_node, at) = common::start(|c| c.stream_idle = Duration::from_millis(300)).await;
    post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await;
    for (what, sql) in [("auto_vacuum", "PRAGMA auto_vacuum = FULL"), ("analysis_limit", "PRAGMA analysis_limit = 10"), ("busy_timeout", "PRAGMA busy_timeout = 7")] {
        let (_, a) = pipeline(at, &J::Null, &[sql]).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let (status, b) = pipeline(at, &a["baton"], &["SELECT 1"]).await;
        println!("settings: a stream with {what} after a pause: {status} {}", b["code"]);
        if status == 200 {
            wrong.push(what);
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// D. A baton that somebody makes up, or has from another database, gets them nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_made_up_baton_is_worth_nothing() {
    let (node, at) = common::start(|_| {}).await;
    pipeline(at, &J::Null, &["CREATE TABLE t(n)"]).await;
    for baton in ["", ".", "x", "x.1.2", "x.1.2.3.4", "x.a.b.c", "x.1.2.99999999999999999999"] {
        assert_eq!(pipeline(at, &json!(baton), &["SELECT 1"]).await.0, 400, "{baton}");
    }
    let mut wrong = vec![];
    for baton in ["x.5.-3.7", "x.0.0.9223372036854775807", "x.0.0.-9223372036854775808", "x.9223372036854775807.9223372036854775807.1"] {
        let before = node.a.written.load(Relaxed);
        let (status, a) = pipeline(at, &json!(baton), &["INSERT INTO t VALUES (1), (2)", "SELECT total_changes(), changes(), last_insert_rowid()"]).await;
        let billed = node.a.written.load(Relaxed) - before;
        println!("made up: {baton}: {status} {} {}, billed {billed}", a["results"][0]["type"], a["results"][1]["response"]["result"]["rows"]);
        if billed < 2 || a["results"][0]["type"] != "ok" {
            wrong.push(baton);
        }
    }
    // An open transaction of one database is out of reach with another's token.
    let (_, mine) = pipeline(at, &J::Null, &["BEGIN", "INSERT INTO t VALUES (9)"]).await;
    let r = reqwest::Client::new().post(format!("http://{at}/v3/pipeline")).bearer_auth("other").body(json!({ "baton": mine["baton"], "requests": [execute("COMMIT")] }).to_string()).send().await.unwrap();
    assert_eq!(r.status(), 400);
    let r = reqwest::Client::new().post(format!("http://{at}/v3/pipeline")).bearer_auth("reader").body(json!({ "baton": mine["baton"], "requests": [execute("COMMIT")] }).to_string()).send().await.unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(pipeline(at, &mine["baton"], &["ROLLBACK"]).await.0, 200);
    assert!(wrong.is_empty(), "{wrong:?}");
}
