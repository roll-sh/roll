//! `/v1/sqlite` and the way to the data API, over HTTP requests to the routers in this process.
//! What the data API itself answers is tested in sqlite-server.

mod common;

sqlite_worker::test_worker!();

use axum::http::StatusCode;
use common::{Node, now_ms};
use serde_json::{Value, json};
use tenant_control::Engine as _;

async fn count(n: &Node, id: &str) -> Value {
    n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "SELECT COUNT(*) FROM t" })).await["results"][0]["rows"][0][0].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_from_its_name_to_the_trash_and_back() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "shop" })).await;
    let id = d["id"].as_str().unwrap();
    let token = d["auth"]["token"].as_str().unwrap();
    assert!(id.starts_with("sq-") && token.starts_with("rlsq_"), "{d}");
    assert_eq!((&d["history_days"], &d["protected"], &d["deleted_ms"]), (&json!(7), &json!(false), &Value::Null));
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (?)", "params": [1] }] })).await;
    assert_eq!(n.data(token, "SELECT 1").await.0, StatusCode::OK);

    let d = n.ok("PATCH", &one, json!({ "name": "store", "history_days": 30 })).await;
    assert_eq!((&d["name"], &d["history_days"]), (&json!("store"), &json!(30)));
    for bad in [json!({ "name": "a b" }), json!({ "history_days": 31 }), json!({ "name": 1 })] {
        let (status, v) = n.call("PATCH", &one, bad).await;
        assert_eq!((status, &v["code"]), (StatusCode::BAD_REQUEST, &json!("invalid")), "{v}");
    }

    // Deleted: refused everywhere, listed among the deleted ones, and back as it was.
    let gone = n.ok("DELETE", &one, Value::Null).await;
    assert_eq!(gone["purge_ms"].as_i64().unwrap() - gone["deleted_ms"].as_i64().unwrap(), 7 * 86_400_000);
    assert_eq!(n.data(token, "SELECT 1").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(n.call("POST", &format!("{one}/query"), json!({ "sql": "SELECT 1" })).await.1["code"], "deleted");
    assert_eq!(n.ok("GET", "/v1/sqlite/databases", Value::Null).await, json!([]));
    assert_eq!(n.ok("GET", "/v1/sqlite/databases?deleted=true", Value::Null).await[0]["id"], id);
    n.ok("POST", &format!("{one}/undelete"), Value::Null).await;
    assert_eq!(n.call("POST", &format!("{one}/undelete"), Value::Null).await.1["code"], "not_deleted");
    assert_eq!(n.data(token, "SELECT 1").await.0, StatusCode::OK);
    assert_eq!(count(&n, id).await, 1);
    assert_eq!(n.call("GET", "/v1/sqlite/databases/sq-nosuch", Value::Null).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_works_until_it_is_revoked_and_is_shown_once() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a", "token": false })).await;
    assert!(d.get("auth").is_none());
    let tokens = format!("/v1/sqlite/databases/{}/tokens", d["id"].as_str().unwrap());
    let t = n.ok("POST", &tokens, json!({ "name": "ci", "access": "read_only" })).await;
    let secret = t["token"].as_str().unwrap();
    assert_eq!(n.data(secret, "SELECT 1").await.0, StatusCode::OK);
    assert_ne!(n.data(secret, "CREATE TABLE t (a)").await.0, StatusCode::OK, "a read-only token wrote");
    let listed = n.ok("GET", &tokens, Value::Null).await;
    assert_eq!((&listed[0]["id"], &listed[0]["access"], listed[0].get("token")), (&t["id"], &json!("read_only"), None));
    assert!(secret.ends_with(listed[0]["hint"].as_str().unwrap()) && listed[0]["last_used_ms"].is_i64(), "{listed}");

    n.ok("DELETE", &format!("{tokens}/{}", t["id"].as_str().unwrap()), Value::Null).await;
    assert_eq!(n.data(secret, "SELECT 1").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(n.data("rlsq_nonsense", "SELECT 1").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(n.call("POST", &tokens, json!({ "expires_ms": now_ms() - 1 })).await.0, StatusCode::BAD_REQUEST);
    // (Long enough for a request on a machine with much else to do.)
    let expires = now_ms() + 2_000;
    let short = n.ok("POST", &tokens, json!({ "expires_ms": expires })).await;
    let short = short["token"].as_str().unwrap();
    assert_eq!(n.data(short, "SELECT 1").await.0, StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis((expires + 50 - now_ms()).max(0) as u64)).await;
    assert_eq!(n.data(short, "SELECT 1").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_and_restores_go_back_to_a_moment() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "main", "protected": true })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let one = format!("/v1/sqlite/databases/{id}");
    let query = format!("{one}/query");
    let run = |sql: &'static str| n.ok("POST", &query, json!({ "sql": sql }));
    run("CREATE TABLE t (a)").await;
    run("INSERT INTO t VALUES (1)").await;
    let then = now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    run("INSERT INTO t VALUES (2)").await;

    let b = n.ok("POST", &format!("{one}/branches"), json!({ "at_ms": then })).await;
    assert_eq!((&b["name"], &b["parent_id"], &b["protected"]), (&json!("main-branch"), &json!(id), &json!(false)));
    assert_eq!((count(&n, b["id"].as_str().unwrap()).await, count(&n, id).await), (json!(1), json!(2)));
    assert_eq!(n.ok("GET", &format!("{one}/branches"), Value::Null).await[0]["id"], b["id"]);
    assert_eq!(n.call("PATCH", &format!("/v1/sqlite/databases/{}", b["id"].as_str().unwrap()), json!({ "protected": true })).await.0, StatusCode::BAD_REQUEST);

    // In place: the same id and tokens; what it was is a deleted database, to look at or go back to.
    let r = n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await;
    assert_eq!((&r["database"]["id"], &r["database"]["protected"]), (&json!(id), &json!(true)));
    assert_eq!((count(&n, id).await, n.data(token, "SELECT 1").await.0), (json!(1), StatusCode::OK));
    let previous = r["previous"].as_str().unwrap();
    let p = n.ok("POST", &format!("/v1/sqlite/databases/{previous}/undelete"), Value::Null).await;
    assert_eq!((&p["name"], count(&n, previous).await), (&json!("main-before-restore"), json!(2)));

    let (status, v) = n.call("POST", &format!("{one}/restore"), json!({ "at_ms": 1 })).await;
    assert_eq!((status, &v["code"]), (StatusCode::BAD_REQUEST, &json!("out_of_history")));
    assert_eq!(n.ok("GET", "/v1/sqlite/databases?deleted=true", Value::Null).await, json!([]), "a restore that failed left something");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_schema_tells_an_agent_what_to_query() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let one = format!("/v1/sqlite/databases/{}", d["id"].as_str().unwrap());
    let ddl = [
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL DEFAULT 'x', up TEXT AS (upper(email)))",
        "CREATE UNIQUE INDEX by_email ON users (email, lower(email)) WHERE id > 1",
        "CREATE TABLE posts (a INT, b INT, author INT REFERENCES users (id) ON DELETE CASCADE, PRIMARY KEY (b, a))",
        "CREATE VIEW emails AS SELECT email FROM users",
        "CREATE TRIGGER tr AFTER INSERT ON users BEGIN SELECT 1; END",
        "CREATE VIRTUAL TABLE docs USING fts5(body)",
    ];
    n.ok("POST", &format!("{one}/query"), json!({ "statements": ddl.map(|sql| json!({ "sql": sql })) })).await;
    let s = n.ok("GET", &format!("{one}/schema"), Value::Null).await;
    let names: Vec<_> = s["tables"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap(), t["kind"].as_str().unwrap())).collect();
    assert_eq!(names, [("docs", "virtual"), ("emails", "view"), ("posts", "table"), ("users", "table")]);
    let (view, posts, users) = (&s["tables"][1], &s["tables"][2], &s["tables"][3]);
    assert_eq!(view["columns"][0]["name"], "email");
    assert_eq!(posts["columns"].as_array().unwrap().iter().map(|c| c["primary_key"].as_i64().unwrap()).collect::<Vec<_>>(), [2, 1, 0]);
    assert_eq!(posts["foreign_keys"], json!([{ "table": "users", "columns": ["author"], "references": ["id"], "on_update": "NO ACTION", "on_delete": "CASCADE" }]));
    assert_eq!(users["columns"][1], json!({ "name": "email", "type": "TEXT", "not_null": true, "default": "'x'", "primary_key": 0, "generated": false }));
    assert_eq!(users["columns"][2]["generated"], true);
    assert_eq!((&users["indexes"][0]["name"], &users["indexes"][0]["unique"], &users["indexes"][0]["partial"], &users["indexes"][0]["columns"]), (&json!("by_email"), &json!(true), &json!(true), &json!(["email", null])));
    assert_eq!((&s["triggers"][0]["name"], &s["triggers"][0]["table"], &s["truncated"]), (&json!("tr"), &json!("users"), &json!(false)));
    // A view over a table that is gone hides nothing else.
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "DROP TABLE users" })).await;
    let s = n.ok("GET", &format!("{one}/schema"), Value::Null).await;
    assert_eq!((s["tables"].as_array().unwrap().len(), &s["tables"][1]["columns"]), (3, &json!([])));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_answers_values_or_sqlites_own_error() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let q = format!("/v1/sqlite/databases/{}/query", d["id"].as_str().unwrap());
    let v = n.ok("POST", &q, json!({ "sql": "SELECT :n + 1 AS n, x'00ff'", "params": { "n": { "integer": "9223372036854775806" } } })).await;
    assert_eq!(v["results"][0]["rows"][0], json!([{ "integer": "9223372036854775807" }, { "blob": "AP8=" }]));
    // One transaction: the first statement is undone with the second.
    let (status, e) = n.call("POST", &q, json!({ "statements": [{ "sql": "CREATE TABLE t (a UNIQUE)" }, { "sql": "SELECT * FROM nope" }] })).await;
    assert_eq!((status, &e["code"], &e["statement"], &e["sqlite_code"], &e["error"]), (StatusCode::BAD_REQUEST, &json!("sql"), &json!(1), &json!("SQLITE_ERROR"), &json!("no such table: nope")));
    assert!(n.call("POST", &q, json!({ "sql": "SELECT * FROM t" })).await.0 == StatusCode::BAD_REQUEST);
    assert!(n.call("POST", &q, json!({ "sql": "CREATE TABLE t (a)", "read_only": true })).await.0 == StatusCode::BAD_REQUEST);
    for bad in [json!({}), json!({ "statements": [] }), json!({ "sql": "SELECT 1", "statements": [] })] {
        assert_eq!(n.call("POST", &q, bad).await.1["code"], "invalid");
    }
}

/// The dump of one database goes into another, as a file and as SQL.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_goes_out_and_into_another() {
    use axum::body::{Body, to_bytes};
    let n = Node::start().await;
    let make = async || n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await["id"].as_str().unwrap().to_string();
    let from = make().await;
    n.ok("POST", &format!("/v1/sqlite/databases/{from}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1), (2)" }] })).await;
    for (format, kind) in [("sqlite", "application/vnd.sqlite3"), ("sql", "application/sql")] {
        let out = n.send(axum::http::Request::get(format!("/v1/sqlite/databases/{from}/dump?format={format}")).body(Body::empty()).unwrap()).await;
        assert!(out.headers()["content-type"].to_str().unwrap().starts_with(kind) && out.headers()["content-disposition"].to_str().unwrap().contains("\"a."));
        let file = to_bytes(out.into_body(), usize::MAX).await.unwrap();
        let to = make().await;
        let import = |file: axum::body::Bytes| n.send(axum::http::Request::post(format!("/v1/sqlite/databases/{to}/import")).header("content-type", kind).body(Body::from(file)).unwrap());
        assert_eq!(import(file.clone()).await.status(), StatusCode::OK, "{format}");
        assert_eq!(count(&n, &to).await, 2);
        if format == "sqlite" {
            assert_eq!(import(file).await.status(), StatusCode::CONFLICT, "it has tables now");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_page_and_search() {
    let n = Node::start().await;
    for i in 0..5 {
        n.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("app_{i}"), "token": false })).await;
    }
    let (mut seen, mut after) = (Vec::new(), String::new());
    loop {
        let (page, next) = n.page(&format!("/v1/sqlite/databases?limit=2{after}")).await;
        seen.extend(page.as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap().to_string()));
        match next {
            Some(c) => after = format!("&after={c}"),
            None => break,
        }
    }
    seen.sort();
    assert_eq!(seen, ["app_0", "app_1", "app_2", "app_3", "app_4"]);
    let found = n.ok("GET", "/v1/sqlite/databases?q=P_3", Value::Null).await;
    assert_eq!((found.as_array().unwrap().len(), &found[0]["name"]), (1, &json!("app_3")));
    assert_eq!(n.ok("GET", "/v1/sqlite/databases?q=%25", Value::Null).await, json!([]), "a wildcard is only a character");
    assert_eq!(n.call("GET", "/v1/sqlite/databases?after=x", Value::Null).await.1["code"], "invalid");

    // Those of one project, a page at a time too.
    let ids: Vec<String> = n.page("/v1/sqlite/databases").await.0.as_array().unwrap().iter().take(3).map(|d| d["id"].as_str().unwrap().to_string()).collect();
    let theirs = ids.clone();
    n.sqlite.control.in_project(Box::new(move |p| Ok(if p == "prj_a" { theirs.clone() } else { vec![] })));
    let of = |v: &Value| v.as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (first, next) = n.page("/v1/sqlite/databases?project=prj_a&limit=2").await;
    let (rest, end) = n.page(&format!("/v1/sqlite/databases?project=prj_a&limit=2&after={}", next.unwrap())).await;
    assert_eq!(([of(&first), of(&rest)].concat(), end), (ids, None));
    assert_eq!(n.ok("GET", "/v1/sqlite/databases?project=prj_b", Value::Null).await, json!([]));
}

/// Usage is counted for who used something, purging takes everything of a database but that with it, and
/// garbage is collected only after there was something to.
#[tokio::test(flavor = "multi_thread")]
async fn housekeeping_purges_and_then_has_nothing_to_do() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    // (Its process says after the answer how long it worked.)
    let written = async {
        n.sqlite.control.usage.flush().await;
        while n.sqlite.control.usage.pending() > 0 {
            n.sqlite.control.usage.flush().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), written).await.expect("all of it is written");
    let u = n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage?days=2"), Value::Null).await;
    assert_eq!((&u["queries"], &u["commits"], &u["by_day"][0]["wakes"]), (&json!(1), &json!(1), &json!(1)));
    assert!(n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await["last_used_ms"].is_i64());

    n.ok("DELETE", &format!("/v1/sqlite/databases/{id}"), Value::Null).await;
    n.sqlite.control.housekeeping().await.unwrap();
    assert!(n.sqlite.control.catalog.find(id).unwrap().is_some(), "still in its days");
    n.sqlite.control.catalog.sql().execute("UPDATE databases SET purge_ms = 1", ()).unwrap();
    n.sqlite.control.housekeeping().await.unwrap();
    assert!(n.sqlite.control.catalog.find(id).unwrap().is_none());
    let count = |of: &str| n.sqlite.control.catalog.sql().query_row(&format!("SELECT COUNT(*) FROM {of}"), (), |r| r.get::<_, i64>(0)).unwrap();
    // (What it did stays, for the bill it is on. It stores nothing from now on.)
    assert_eq!((count("tokens"), count("usage_days WHERE queries = 1 AND stored_bytes + growing_bytes + kept_bytes = 0")), (0, 1));
    let before = n.sqlite.control.log.stats();
    n.sqlite.control.housekeeping().await.unwrap();
    assert_eq!(n.sqlite.control.log.stats(), before, "idle housekeeping asked object storage for something");
}

/// Its process holds SQLite's memory, so it goes soon; the open database stays a while for the next request.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_databases_process_ends_before_the_database_closes() {
    let shared = common::Shared::new("sqlite_quiet");
    let n = shared.node_with("test", std::time::Duration::from_secs(60)).await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let query = format!("/v1/sqlite/databases/{}/query", d["id"].as_str().unwrap());
    n.ok("POST", &query, json!({ "sql": "CREATE TABLE t (a)" })).await;
    for round in 0..2 {
        // Its own, and the one it was forked from.
        assert_eq!(n.sqlite.engine.processes(), 2);
        let gone = async {
            while n.sqlite.engine.processes() == 2 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(8), gone).await.expect("its process ends");
        assert_eq!(n.sqlite.engine.open_now(), 1);
        n.ok("POST", &query, json!({ "sql": "INSERT INTO t VALUES (1)" })).await;
        let r = n.ok("POST", &query, json!({ "sql": "SELECT COUNT(*) FROM t" })).await;
        assert_eq!(r["results"][0]["rows"], json!([[round + 1]]));
    }
    n.sqlite.control.usage.flush().await;
    let u = n.ok("GET", &format!("/v1/sqlite/databases/{}/usage", d["id"].as_str().unwrap()), Value::Null).await;
    assert_eq!((&u["wakes"], &u["queries"]), (&json!(1), &json!(5)), "{u}");
}

/// An account's databases share what one account may have of a node: many of them don't take what others need.
#[tokio::test(flavor = "multi_thread")]
async fn an_accounts_databases_share_one_place_on_the_node() {
    let shared = common::Shared::new("sqlite_payer");
    let wait = std::time::Duration::from_millis(300);
    let workers = sqlite_worker::Share { node: 10, owner: 1, database: 1 };
    let n = shared.node_of("test", sqlite_control::engine::IDLE, sqlite_worker::Config { workers, wait, ..sqlite_worker::Config::new(sqlite_worker::Program::test()) }).await;
    let mut ids = Vec::new();
    for name in ["mine", "mine-too", "theirs"] {
        ids.push(n.ok("POST", "/v1/sqlite/databases", json!({ "name": name })).await["id"].as_str().unwrap().to_string());
    }
    let theirs = ids[2].clone();
    n.sqlite.control.paid_by(Box::new(move |id| Ok(Some(tenant_control::Payer { account: if id == theirs { "usr_b" } else { "usr_a" }.into(), percent: 100 }))));
    let ask = async |id: &str| n.call("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "SELECT 1" })).await;
    assert_eq!(ask(&ids[0]).await.0, StatusCode::OK);
    let (status, e) = ask(&ids[1]).await;
    assert_eq!((status, &e["code"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("busy")), "{e}");
    assert_eq!(ask(&ids[2]).await.0, StatusCode::OK);
}

/// What a process claims to have done is kept within bounds, and spoils nobody else's count.
#[tokio::test(flavor = "multi_thread")]
async fn an_absurd_count_is_only_its_own_databases() {
    use tenant_control::{Used, count};
    let n = Node::start().await;
    let mut ids = Vec::new();
    for name in ["absurd", "honest"] {
        ids.push(n.ok("POST", "/v1/sqlite/databases", json!({ "name": name })).await["id"].as_str().unwrap().to_string());
    }
    let usage = &n.sqlite.control.usage;
    for _ in 0..3 {
        usage.add(&ids[0], Used { rows_read: i64::MAX, rows_written: count(u64::MAX), ..Default::default() });
        usage.add(&ids[1], Used { rows_read: 5, ..Default::default() });
        usage.flush().await;
        assert_eq!(usage.pending(), 0);
    }
    let read = async |id: &str| n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage"), Value::Null).await["rows_read"].as_i64().unwrap();
    assert_eq!(read(&ids[1]).await, 15);
    assert!(read(&ids[0]).await > 1 << 50);
}

/// What a database costs that is woken by one read and goes back to sleep: three requests at most, and
/// nothing stored (docs/databases/README.md, "What it costs"). Branches of it make no difference.
#[tokio::test(flavor = "multi_thread")]
async fn a_wake_that_only_reads_stores_nothing() {
    let shared = common::Shared::new("sqlite_wake_cost");
    let n = shared.node_with("test", std::time::Duration::from_millis(200)).await;
    let asleep = async || {
        let gone = async {
            while n.sqlite.engine.open_now() > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), gone).await.expect("it goes to sleep");
    };
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let one = format!("/v1/sqlite/databases/{}", d["id"].as_str().unwrap());
    n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] })).await;
    for _ in 0..5 {
        n.ok("POST", &format!("{one}/branches"), json!({ "token": false })).await;
    }
    asleep().await;
    let before = n.sqlite.control.log.stats();
    let r = n.ok("POST", &format!("{one}/query"), json!({ "sql": "SELECT a FROM t" })).await;
    assert_eq!(r["results"][0]["rows"], json!([[1]]));
    asleep().await;
    let now = n.sqlite.control.log.stats();
    println!("a wake that reads: {} GETs, {} PUTs, {} LISTs", now.gets - before.gets, now.puts - before.puts, now.lists - before.lists);
    assert!(now.gets - before.gets <= 3 && now.puts == before.puts && now.lists == before.lists && now.deletes == before.deletes, "{before:?} {now:?}");
    // What it stores is still counted, from when it was written.
    n.sqlite.control.usage.flush().await;
    assert!(n.ok("GET", &format!("{one}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap() > 0);
}

/// A client that never lets a database sleep: what it stores counts all the same, also where nobody set limits or pays for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_never_closes_shows_what_it_stores() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    for (sql, written) in [("CREATE TABLE t AS SELECT randomblob(1000000) AS a", 1_000_000), ("INSERT INTO t VALUES (randomblob(1000000))", 2_000_000)] {
        n.ok("POST", &format!("{one}/query"), json!({ "sql": sql })).await;
        // (As every minute.)
        n.sqlite.control.usage.flush().await;
        let stored = n.ok("GET", &format!("{one}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap();
        assert!(stored > written, "{stored} of {written}");
    }
    assert!(n.sqlite.engine.size_now(id, &format!("sqlite/{id}"), std::time::Duration::ZERO).is_some(), "it closed meanwhile");
}

/// A restore whose last step was done and not confirmed (the control plane's own database went away just then), and one that took
/// so long that its copy is about to be purged: the database keeps its data, what was restored or what it had.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_nobody_can_tell_the_outcome_of_loses_nothing() {
    for done in [true, false] {
        let n = Node::start().await;
        let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
        let id = d["id"].as_str().unwrap();
        let one = format!("/v1/sqlite/databases/{id}");
        n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] })).await;
        let then = now_ms();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        n.ok("POST", &format!("{one}/query"), json!({ "sql": "INSERT INTO t VALUES (2)" })).await;
        let catalog = n.sqlite.control.catalog.clone();
        n.sqlite.control.on_branch(Box::new(move |d, copy| {
            if done {
                assert!(catalog.swap(d, copy).unwrap());
            } else {
                catalog.sql().execute("UPDATE databases SET purge_ms = 1 WHERE id = ?1", code_sql::params![copy.id]).unwrap();
            }
            Ok(())
        }));
        let (status, e) = n.call("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{e}");
        n.sqlite.control.housekeeping().await.unwrap();
        assert_eq!(count(&n, id).await, json!(if done { 1 } else { 2 }));
        let left = n.ok("GET", "/v1/sqlite/databases?deleted=true", Value::Null).await;
        assert_eq!(left.as_array().unwrap().len(), done as usize, "{left}");
        if done {
            let was = left[0]["id"].as_str().unwrap();
            n.ok("POST", &format!("/v1/sqlite/databases/{was}/undelete"), Value::Null).await;
            assert_eq!(count(&n, was).await, json!(2));
        }
    }
}

/// A restored database and a branch of an earlier moment are got ready before anybody uses them, and say so until then: also when the node
/// that made them is gone, and when storage is away for a while.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_restored_gets_ready_by_itself() {
    let shared = common::Shared::new("sqlite_ready");
    let n = shared.node("a").await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] })).await;
    let then = now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "INSERT INTO t VALUES (2)" })).await;
    let state = async |n: &Node, id: &str| {
        let d = n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await;
        (d["restoring_ms"].is_i64(), d["restoring_failed_ms"].is_i64())
    };
    let ready = async |n: &Node, id: &str| {
        while state(n, id).await.0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let r = n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await;
    assert!(r["database"]["restoring_ms"].is_i64(), "{r}");
    let b = n.ok("POST", &format!("{one}/branches"), json!({ "at_ms": then })).await;
    let now = n.ok("POST", &format!("{one}/branches"), json!({ "name": "now" })).await;
    assert!(b["restoring_ms"].is_i64() && now["restoring_ms"].is_null(), "{b} {now}");
    for id in [id, b["id"].as_str().unwrap()] {
        tokio::time::timeout(std::time::Duration::from_secs(10), ready(&n, id)).await.expect("it gets ready");
        assert!(n.sqlite.control.engine().is_open(id), "nobody opened it");
        assert_eq!(count(&n, id).await, json!(1));
    }
    // Another is made just as its node ends: whoever looks next does it, once storage is there.
    let catalog = n.sqlite.control.catalog.clone();
    n.sqlite.control.engine().close(id).await.unwrap();
    catalog.sql().execute("UPDATE databases SET restoring_ms = ?2 WHERE id = ?1", code_sql::params![id, now_ms()]).unwrap();
    drop(n);
    let n = shared.node("b").await;
    shared.storage.away(true);
    n.sqlite.control.prepare_due().await.unwrap();
    assert_eq!(state(&n, id).await, (true, true));
    shared.storage.away(false);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    catalog.sql().execute("UPDATE databases SET restoring_failed_ms = restoring_ms + 1 WHERE id = ?1", [id]).unwrap();
    n.sqlite.control.prepare_due().await.unwrap();
    assert_eq!(state(&n, id).await, (false, false));
    assert_eq!(count(&n, id).await, json!(1));
}

/// Every stored byte is on one bill: a restored database's past is in the trash with it, and what is kept of a
/// purged one is its branches' to pay, as the collection of garbage finds.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_stored_is_on_one_databases_bill() {
    let mut shared = common::Shared::new("sqlite_bill");
    shared.log.quarantine = std::time::Duration::from_secs(3);
    let n = shared.node("test").await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    let stored = async |id: &str| n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap();
    n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (randomblob(3000000))" }] })).await;
    let then = now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    // (It's open: what it takes is only known when it closes, in the middle of the restore.)
    let was = n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await["previous"].as_str().unwrap().to_string();
    let past = stored(&was).await;
    assert!(stored(id).await == 0 && past > 3_000_000, "{past}");

    // It is purged, and the restored one still needs its rows.
    let catalog = &n.sqlite.control.catalog;
    let collect = async || {
        // (Not only once a day.)
        catalog.sql().execute("DELETE FROM jobs WHERE name = 'garbage'", ()).unwrap();
        n.sqlite.control.housekeeping().await.unwrap()
    };
    catalog.sql().execute("UPDATE databases SET purge_ms = 1 WHERE id = ?1", [&was]).unwrap();
    let paid = async {
        while stored(id).await < 3_000_000 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            collect().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(40), paid).await.expect("somebody pays for it");
    let kept = stored(id).await;
    assert!(kept <= past, "{kept} of {past}");
    // What it stores itself comes on top, and stays when nothing is kept for it any more.
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "INSERT INTO t VALUES (randomblob(100000))" })).await;
    n.sqlite.engine.close(id).await.unwrap();
    n.sqlite.control.usage.flush().await;
    let both = stored(id).await;
    assert!(both > kept + 100_000, "{both}");
    let of: String = catalog.sql().query_row("SELECT made_by FROM kept", (), |r| r.get(0)).unwrap();
    catalog.keep(&[tenant_log::Kept { of: "mysql/my-x".into(), by: vec![("mysql/my-y".into(), 9)] }, tenant_log::Kept { of, by: vec![] }]).unwrap();
    assert_eq!(stored(id).await, both - kept);
}

/// The old data can't be closed in the middle of a restore: what it had grown by is on its own bill then, as it was last told.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_cant_close_the_old_data_loses_nothing_of_its_bill() {
    let shared = common::Shared::new("sqlite_bill_unclosed");
    let n = shared.node("test").await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    let stored = async |id: &str| n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap();
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "CREATE TABLE t AS SELECT randomblob(1000000) AS a" })).await;
    n.sqlite.control.usage.flush().await;
    let grown = stored(id).await;
    assert!(grown > 1_000_000, "{grown}");
    // (This is asked once the copy is made, right before the data is swapped.)
    let storage = shared.storage.clone();
    n.sqlite.control.on_branch(Box::new(move |_, _| {
        storage.away(true);
        Ok(())
    }));
    let was = n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": now_ms() })).await["previous"].as_str().unwrap().to_string();
    shared.storage.away(false);
    assert_eq!((stored(id).await, stored(&was).await), (0, grown));
}

/// A client asks for the restored database before anybody closed the old data, which says only then how large it is: that is on
/// the old data's bill and never on the restored one's. What data stores that no database has any more is on nobody's.
#[tokio::test(flavor = "multi_thread")]
async fn a_size_belongs_to_the_data_and_not_to_who_had_it() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    let c = &n.sqlite.control;
    let sql = async |sql: &str| n.ok("POST", &format!("{one}/query"), json!({ "sql": sql })).await;
    let stored = async |id: &str| {
        c.usage.flush().await;
        n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap()
    };
    sql("CREATE TABLE t (a)").await;
    let small = n.ok("POST", &format!("{one}/branches"), json!({ "token": false })).await["id"].as_str().unwrap().to_string();
    sql("INSERT INTO t VALUES (randomblob(1000000))").await;
    assert!(stored(id).await > 1_000_000);
    sql("INSERT INTO t VALUES (randomblob(1000000))").await;

    // (A restore as far as this, with nobody who closes the old data.)
    n.ok("DELETE", &format!("/v1/sqlite/databases/{small}"), Value::Null).await;
    assert!(c.catalog.swap(&c.catalog.live(id).unwrap(), &c.catalog.find(&small).unwrap().unwrap()).unwrap());
    assert_eq!(sql("SELECT COUNT(*) FROM t").await["results"][0]["rows"], json!([[0]]));
    // (Both have closed before either's size is written.)
    n.sqlite.engine.close(id).await.unwrap();
    let (new, old) = (stored(id).await, stored(&small).await);
    assert!(new < 100_000 && old > 2_000_000, "{new} and {old}");
    assert_eq!(c.catalog.find(&small).unwrap().unwrap().last_used_ms, None, "nobody used the one in the trash");
    let gone = tenant_control::Closed { tenant: "sqlite/sq-gone".into(), size_bytes: Some(9_000_000), stored_bytes: Some(9_000_000) };
    c.usage.add(id, tenant_control::Used { closed: vec![gone], ..Default::default() });
    assert_eq!((stored(id).await, stored(&small).await), (new, old));
}

/// What the collection of garbage holds back is told, with the time since when, until somebody has put it right
/// (docs/databases/garbage.md). It's what the metric `GarbageStoppedHours` is made of.
#[tokio::test(flavor = "multi_thread")]
async fn garbage_that_is_held_back_is_told_until_it_is_put_right() {
    let mut shared = common::Shared::new("sqlite_held");
    shared.log.quarantine = std::time::Duration::ZERO;
    let n = shared.node("test").await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] })).await;
    n.sqlite.engine.close(id).await.unwrap();
    // (Which also says that something was written.)
    n.sqlite.control.usage.flush().await;
    let (catalog, objects) = (&n.sqlite.control.catalog, n.sqlite.control.log.objects());
    let collect = async || {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        // (Not only once a day.)
        catalog.sql().execute("DELETE FROM jobs WHERE name = 'garbage'", ()).unwrap();
        n.sqlite.control.housekeeping().await.unwrap();
        let ran = catalog.sql().query_row("SELECT COUNT(*) FROM jobs WHERE name = 'garbage'", (), |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(ran, 1, "a pass ran");
        catalog.garbage_stopped_ms().unwrap()
    };
    assert_eq!(collect().await, None);
    let key = format!("dblog/t/sqlite/{id}/manifest.json");
    // Something changes there, so a pass looks at it, and can't read what it needs.
    n.sqlite.control.log.set_retention(&format!("sqlite/{id}"), std::time::Duration::from_secs(9)).await.unwrap();
    n.sqlite.control.log.flush().await.unwrap();
    let was = objects.get(&key).await.unwrap().unwrap();
    objects.put(&key, "{".into()).await.unwrap();
    let since = collect().await.expect("it is told");
    assert!((now_ms() - since) < 60_000, "{since}");
    for _ in 0..3 {
        assert_eq!(collect().await, Some(since), "since the first time");
    }
    objects.put(&key, was).await.unwrap();
    assert_eq!(collect().await, None);
}

/// A database that sleeps while its history grows old is on the bill with what it has left, not with what it closed with.
/// But what it said since the collection began is newer.
#[tokio::test(flavor = "multi_thread")]
async fn a_sleeping_database_is_billed_for_the_history_it_still_has() {
    let mut shared = common::Shared::new("sqlite_asleep");
    shared.log.quarantine = std::time::Duration::from_secs(2);
    let n = shared.node("test").await;
    let c = &n.sqlite.control;
    let mut ids = Vec::new();
    for name in ["sleeps", "was used since"] {
        let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": name.replace(' ', "-") })).await;
        let id = d["id"].as_str().unwrap().to_string();
        let sql = async |sql: &str| n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": sql })).await;
        sql("CREATE TABLE t (a)").await;
        sql("INSERT INTO t VALUES (randomblob(200000))").await;
        for _ in 0..5 {
            sql("UPDATE t SET a = randomblob(200000)").await;
            n.sqlite.engine.close(&id).await.unwrap();
        }
        ids.push(id);
    }
    c.usage.flush().await;
    let stored = |id: &str| c.usage.totals(id, 1).unwrap().storage_bytes;
    let before = [stored(&ids[0]), stored(&ids[1])];
    assert!(before[0] > 1_000_000, "{before:?}");
    c.catalog.sql().execute("UPDATE databases SET last_used_ms = ?2 WHERE id = ?1", code_sql::params![&ids[1], now_ms() + 3_600_000]).unwrap();
    // (As if its days were over.)
    for id in &ids {
        c.log.set_retention(&format!("sqlite/{id}"), std::time::Duration::ZERO).await.unwrap();
    }
    let less = async {
        while stored(&ids[0]) > 500_000 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            c.catalog.sql().execute("DELETE FROM jobs WHERE name = 'garbage'", ()).unwrap();
            c.housekeeping().await.unwrap();
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(40), less).await.expect("its bill follows");
    assert_eq!(stored(&ids[0]) as u64, c.log.stored_bytes(&format!("sqlite/{}", ids[0])).await.unwrap().0);
    assert_eq!(stored(&ids[1]), before[1]);
}

/// A node whose clock is ahead purges nothing that was undeleted on another at the last moment; and once it has begun nobody
/// undeletes what is going.
#[tokio::test]
async fn what_is_undeleted_just_in_time_stays() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let (one, catalog) = (format!("/v1/sqlite/databases/{id}"), &n.sqlite.control.catalog);
    assert_eq!(n.data(token, "CREATE TABLE t (a)").await.0, 200);
    n.ok("DELETE", &one, Value::Null).await;
    // (As housekeeping finds it.)
    let due = catalog.find(id).unwrap().unwrap();
    n.ok("POST", &format!("{one}/undelete"), Value::Null).await;
    assert!(!catalog.condemn(&due, due.purge_ms.unwrap()).unwrap());
    // Deleted again, it has all of its days.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    n.ok("DELETE", &one, Value::Null).await;
    assert!(!catalog.condemn(&due, due.purge_ms.unwrap()).unwrap());
    let due = catalog.find(id).unwrap().unwrap();
    assert!(catalog.condemn(&due, due.purge_ms.unwrap()).unwrap());
    assert_eq!(n.call("POST", &format!("{one}/undelete"), Value::Null).await.0, StatusCode::NOT_FOUND);
    // (One that couldn't be purged at once is the next time.)
    n.sqlite.control.housekeeping().await.unwrap();
    assert!(catalog.find(id).unwrap().is_none());
}

/// What an account may have (docs/databases/README.md): past the number nothing new is made, past the storage nothing
/// grows, and deleting helps at once.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_has_what_its_plan_gives() {
    use tenant_control::{Allowance, Limits};
    let n = Node::start().await;
    let limits = Some(Limits::new(2, 2_000_000, 10));
    n.sqlite.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    n.sqlite.control.paid_by(Box::new(|_| Ok(Some(tenant_control::Payer { account: "usr_a".into(), percent: 100 }))));
    let all = "/v1/sqlite/databases";
    let make = async || n.call("POST", all, json!({ "name": "a" })).await;
    let (_, a) = make().await;
    let (_, b) = make().await;
    let (a, b) = (a["id"].as_str().unwrap(), b["id"].as_str().unwrap());
    let refused = |r: (StatusCode, Value)| assert_eq!((r.0, &r.1["code"]), (StatusCode::CONFLICT, &json!("limit_reached")), "{}", r.1);
    refused(make().await);
    refused(n.call("POST", &format!("{all}/{a}/branches"), json!({})).await);
    n.ok("DELETE", &format!("{all}/{b}"), Value::Null).await;
    let c = n.ok("POST", all, json!({ "name": "c" })).await;
    refused(n.call("POST", &format!("{all}/{b}/undelete"), Value::Null).await);

    // Within a minute, which is when what databases did is written.
    let sql = async |id: &str, sql: &str| n.call("POST", &format!("{all}/{id}/query"), json!({ "sql": sql })).await;
    sql(a, "CREATE TABLE t (a)").await;
    let then = now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    // It knows how much is left, and what doesn't fit isn't there at all.
    let too_much = async || {
        let (status, full) = sql(a, "INSERT INTO t VALUES (randomblob(1500000))").await;
        assert!(status == StatusCode::BAD_REQUEST && full.to_string().contains("may not grow"), "{status} {full}");
    };
    assert_eq!(sql(a, "INSERT INTO t VALUES (randomblob(1500000))").await.0, StatusCode::OK);
    too_much().await;
    // (To its last page: a few more are there for a delete.)
    while sql(a, "INSERT INTO t VALUES (randomblob(3000))").await.0 == StatusCode::OK {}
    n.sqlite.control.usage.flush().await;
    too_much().await;
    refused(make().await);
    assert_eq!(sql(a, "SELECT COUNT(*) FROM t WHERE length(a) > 3000").await.1["results"][0]["rows"], json!([[1]]));
    // (It's open still. What it grew by counts, and once.)
    let had = n.sqlite.control.catalog.held("usr_a").unwrap().stored_bytes;
    assert!((2_000_000..2_100_000).contains(&had), "{had}");
    let usage = n.ok("GET", &format!("{all}/{a}/usage"), Value::Null).await;
    let is = json!({
        "plan": "free", "databases": 2, "max_databases": 2, "stored_bytes": had, "max_stored_bytes": 2_000_000,
        "all_bytes": usage["account"]["all_bytes"], "max_all_bytes": 20_000_000, "stops_at_bytes": 40_000_000, "stops_from_ms": null,
    });
    assert_eq!((&usage["account"], &usage["cost"]), (&is, &Value::Null));
    // The other one's too, which is opened only now.
    let c = c["id"].as_str().unwrap();
    let (_, full) = sql(c, "CREATE TABLE t AS SELECT randomblob(1000000) AS a").await;
    assert!(full.to_string().contains("may not grow"), "{full}");
    // A restore is no new database. What was too much is a deleted one's then.
    n.ok("POST", &format!("{all}/{a}/restore"), json!({ "at_ms": then })).await;
    n.ok("POST", &format!("{all}/{a}/query"), json!({ "sql": "INSERT INTO t VALUES (randomblob(100000))" })).await;
}

/// What is left is said of what was there when it was counted, about once a minute. A database that closes and opens again before the next
/// time has what it wrote since still taken off.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_left_is_left_once_however_often_it_opens() {
    use tenant_control::{Allowance, Limits};
    let shared = common::Shared::new("sqlite_left_once");
    let n = shared.node_with("a", std::time::Duration::from_millis(100)).await;
    let limits = Some(Limits::new(2, 2_000_000, 10));
    n.sqlite.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    n.sqlite.control.paid_by(Box::new(|_| Ok(Some(tenant_control::Payer { account: "usr_a".into(), percent: 100 }))));
    let id = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await["id"].as_str().unwrap().to_string();
    let path = format!("/v1/sqlite/databases/{id}/query");
    n.ok("POST", &path, json!({ "sql": "CREATE TABLE t (a)" })).await;
    for (bytes, fits) in [(1_200_000, true), (1_200_000, false), (500_000, true), (500_000, false)] {
        let closed = async {
            while n.sqlite.engine.is_open(&id) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), closed).await.expect("nobody uses it");
        let (status, said) = n.call("POST", &path, json!({ "sql": format!("INSERT INTO t VALUES (randomblob({bytes}))") })).await;
        assert!(if fits { status == StatusCode::OK } else { said.to_string().contains("may not grow") }, "{bytes}: {status} {said}");
    }
    // Nothing was counted in between: the catalog says nothing of all this yet.
    assert_eq!(n.sqlite.control.catalog.held("usr_a").unwrap().stored_bytes, 0);
}

/// What accounts used is on their bills by day: who paid when the day ended, databases that are gone since, and none for
/// a database that sleeps, whose bytes stay on its account's.
#[tokio::test(flavor = "multi_thread")]
async fn a_days_use_is_on_the_bill_of_who_paid_then() {
    use std::sync::{Arc, Mutex};
    use tenant_control::{DAY_MS, Item, Payer, Prices};
    let n = Node::start().await;
    let c = &n.sqlite.control;
    // Two databases, and whose they are.
    let of: Arc<Mutex<std::collections::HashMap<String, String>>> = Arc::default();
    let (one, all) = (of.clone(), of.clone());
    c.paid_by(Box::new(move |id| Ok(one.lock().unwrap().get(id).map(|a| Payer { account: a.clone(), percent: 100 }))));
    c.payers(Box::new(move || Ok(all.lock().unwrap().clone())));
    let bills: Arc<Mutex<Vec<Item>>> = Arc::default();
    let to = bills.clone();
    c.charges(Prices { usd_per_gb_month: 0.3, usd_per_million_rows_read: 0.001, usd_per_million_rows_written: 1.0 }, Box::new(move |items| {
        to.lock().unwrap().extend(items);
        Box::pin(async { Ok(()) })
    }));
    let mut ids = vec![];
    for name in ["stays", "goes"] {
        let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": name })).await;
        let id = d["id"].as_str().unwrap().to_string();
        of.lock().unwrap().insert(id.clone(), "usr_a".into());
        n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (randomblob(500000))" }] })).await;
        n.sqlite.engine.close(&id).await.unwrap();
        ids.push(id);
    }
    c.usage.add(&ids[0], tenant_control::Used { work_us: 40_000, ..Default::default() });
    c.usage.flush().await;
    // (Whoever sets prices asks for a day by account. Working time is there, and on no bill.)
    let today = c.catalog.used_on(c.catalog.sql().query_row("SELECT MAX(day) FROM usage_days", [] as [i64; 0], |r| r.get::<_, i64>(0)).unwrap()).unwrap();
    assert!(matches!(&today[..], [d] if d.account == "usr_a" && d.rows_written >= 2 && d.work_us >= 40_000), "{today:?}");
    // Today isn't over, and what was before there were prices costs nothing.
    c.bill().await.unwrap();
    assert!(bills.lock().unwrap().is_empty());

    // A day later.
    let tomorrow = || c.catalog.sql().write(|c| c.execute_batch(&format!("UPDATE usage_days SET day = 1 - day; UPDATE usage_days SET day = -day; UPDATE jobs SET at_ms = at_ms - {DAY_MS} WHERE name = 'billed';"))).unwrap();
    let said = || std::mem::take(&mut *bills.lock().unwrap()).into_iter().filter(|i| !i.key.contains(":read:")).map(|i| (i.account, i.description.split(" on ").next().unwrap().to_string(), i.quantity)).collect::<Vec<_>>();
    tomorrow();
    // In between one of them was purged, and the other went to somebody else in its sleep.
    c.catalog.sql().execute("UPDATE databases SET deleted_ms = 1, purge_ms = 1 WHERE id = ?1", [&ids[1]]).unwrap();
    of.lock().unwrap().remove(&ids[1]);
    of.lock().unwrap().insert(ids[0].clone(), "org_b".into());
    c.housekeeping().await.unwrap();
    assert!(c.catalog.find(&ids[1]).unwrap().is_none());
    let bill = said();
    assert_eq!(bill.iter().map(|b| (b.0.as_str(), b.1.as_str())).collect::<Vec<_>>(), [("usr_a", "Stored"), ("usr_a", "Rows written")], "{bill:?}");
    // (GB-hours, of both.)
    let gb_hours = c.usage.totals(&ids[0], 1).unwrap().storage_bytes as f64 / 1e9 * 24.0;
    assert!(gb_hours > 0.5e6 / 1e9 * 24.0 && bill[0].2 > 1.5 * gb_hours, "{gb_hours} {bill:?}");
    c.bill().await.unwrap();
    assert!(said().is_empty(), "a day is billed once");

    // Then it did nothing, and has a new owner.
    tomorrow();
    c.bill().await.unwrap();
    let bill = said();
    assert_eq!(bill.iter().map(|b| (b.0.as_str(), b.1.as_str())).collect::<Vec<_>>(), [("org_b", "Stored")], "{bill:?}");
    assert!((bill[0].2 - gb_hours).abs() < 1e-9, "{gb_hours} {bill:?}");
    let days = c.catalog.sql().query_row("SELECT COUNT(*) FROM usage_days WHERE id = ?1", [&ids[0]], |r| r.get::<_, i64>(0)).unwrap();
    tomorrow();
    c.bill().await.unwrap();
    assert_eq!(said(), bill);
    assert_eq!(c.catalog.sql().query_row("SELECT COUNT(*) FROM usage_days WHERE id = ?1", [&ids[0]], |r| r.get::<_, i64>(0)).unwrap(), days, "a day of sleep has a row");
}

/// What roll does with a database by itself needs nothing of its worker: it doesn't wait for a turn, however many others have theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_a_restore_and_a_close_wait_for_nobodys_turn() {
    let shared = common::Shared::new("sqlite_turns");
    let n = shared.node_of("test", sqlite_control::engine::IDLE, sqlite_worker::Config { cores: sqlite_worker::Cores::new(1), ..sqlite_worker::Config::new(sqlite_worker::Program::test()) }).await;
    // (Each is another's.)
    n.sqlite.control.paid_by(Box::new(|id| Ok(Some(tenant_control::Payer { account: id.into(), percent: 100 }))));
    let mut ids = vec![];
    for name in ["mine", "one", "two", "three", "four", "five"] {
        ids.push(n.ok("POST", "/v1/sqlite/databases", json!({ "name": name })).await["id"].as_str().unwrap().to_string());
    }
    let mine = format!("/v1/sqlite/databases/{}", ids[0]);
    n.ok("POST", &format!("{mine}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] })).await;
    let before = common::now_ms();
    let endless = json!({ "sql": "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s" });
    let paths: Vec<_> = ids.iter().map(|id| format!("/v1/sqlite/databases/{id}/query")).collect();
    let work = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let timed = async |what: &str, method: &str, path: String, body: Value| {
            let began = std::time::Instant::now();
            n.ok(method, &path, body).await;
            println!("{what} beside five others at work: {:?}", began.elapsed());
            assert!(began.elapsed() < std::time::Duration::from_secs(2), "{what}: {:?}", began.elapsed());
        };
        timed("a branch", "POST", format!("{mine}/branches"), json!({ "name": "branch" })).await;
        timed("a restore", "POST", format!("{mine}/restore"), json!({ "at_ms": before })).await;
        timed("a delete", "DELETE", mine.clone(), Value::Null).await;
    };
    tokio::select! {
        () = work => {}
        _ = futures::future::join_all(paths[1..].iter().map(|p| n.call("POST", p, endless.clone()))) => panic!("they work for 30 s"),
        _ = async { loop { n.call("POST", &paths[0], endless.clone()).await; tokio::time::sleep(std::time::Duration::from_millis(10)).await; } } => {}
    }
}

/// Nobody waits for a place while having one that somebody else waits for: whatever eight databases of four owners do at once, all of it
/// ends, with as few places as there can be, and every place is free afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn whatever_wants_a_place_at_once_ends() {
    use axum::body::Body;
    use axum::http::Request;
    use std::time::{Duration, Instant};
    for places in [1, 2, 4] {
        let cores = sqlite_worker::Cores::new(places);
        let shared = common::Shared::new("sqlite_places");
        let n = shared.node_of("test", sqlite_control::engine::IDLE, sqlite_worker::Config { cores: cores.clone(), ..sqlite_worker::Config::new(sqlite_worker::Program::test()) }).await;
        // (Two each. What is made on the way is a fifth one's.)
        let of: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>> = Default::default();
        let owners = of.clone();
        n.sqlite.control.paid_by(Box::new(move |id| {
            let owner = owners.lock().unwrap().get(id).copied().unwrap_or(4);
            Ok(Some(tenant_control::Payer { account: format!("usr_{owner}"), percent: 100 }))
        }));
        let mut ids = vec![];
        for i in 0..8 {
            let id = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "d" })).await["id"].as_str().unwrap().to_string();
            of.lock().unwrap().insert(id.clone(), i / 2);
            n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (randomblob(200000))" }] })).await;
            ids.push(id);
        }
        let began = Instant::now();
        let one = async |i: usize, id: &str| {
            let at = format!("/v1/sqlite/databases/{id}");
            let query = async |body: Value| n.call("POST", &format!("{at}/query"), body).await;
            let sort = json!({ "sql": "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 40000) SELECT count(*) FROM (SELECT i FROM s ORDER BY random() LIMIT 30000)" });
            // More statements than places, and a transaction that writes between them.
            let writes = json!({ "statements": [{ "sql": "INSERT INTO t SELECT randomblob(3000000)" }, { "sql": "DELETE FROM t WHERE length(a) > 1000000" }], "transaction": true });
            let all = tokio::join!(query(sort.clone()), query(sort.clone()), query(sort.clone()), query(sort.clone()), query(sort.clone()), query(writes));
            for (status, said) in [all.0, all.1, all.2, all.3, all.4, all.5] {
                assert_eq!(status, StatusCode::OK, "{said}");
            }
            match i % 4 {
                // A file goes out and into a new database, which is checked there.
                0 => {
                    let r = n.send(Request::get(format!("{at}/dump?format=sqlite")).body(Body::empty()).unwrap()).await;
                    let file = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
                    let to = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "copy" })).await["id"].as_str().unwrap().to_string();
                    let r = n.send(Request::post(format!("/v1/sqlite/databases/{to}/import")).header("content-type", "application/vnd.sqlite3").body(Body::from(file)).unwrap()).await;
                    assert_eq!(r.status(), StatusCode::OK);
                }
                1 => _ = n.ok("POST", &format!("{at}/branches"), json!({ "name": "b" })).await,
                // Under a statement of its own, as the next one.
                2 => {
                    let (_, closed) = tokio::join!(query(sort.clone()), async {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        n.sqlite.engine.close(id).await
                    });
                    closed.unwrap();
                }
                _ => {
                    let then = common::now_ms();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    tokio::join!(query(sort.clone()), async {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        n.ok("POST", &format!("{at}/restore"), json!({ "at_ms": then })).await
                    });
                }
            }
        };
        let all = futures::future::join_all(ids.iter().enumerate().map(|(i, id)| one(i, id)));
        tokio::time::timeout(Duration::from_secs(60), all).await.unwrap_or_else(|_| panic!("{places} places: it stands still"));
        println!("{places} places: all of it after {:?}", began.elapsed());
        let runs = cores.runs(&sqlite_worker::Who::new("last", "last"));
        let every = futures::future::join_all((0..places).map(|_| runs.beside()));
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), every).await.expect("a place never came back").len(), places);
    }
}

/// A small database that is written over and over stores much more than its data. Its history gets shorter for that, which its
/// page can say, and nothing is refused; once there is room, it goes back as far as was asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_with_too_much_history_has_less_of_it() {
    use tenant_control::{Allowance, Limits, Payer};
    let mut shared = common::Shared::new("sqlite_history");
    shared.log.quarantine = std::time::Duration::from_secs(2);
    let n = shared.node("test").await;
    let c = &n.sqlite.control;
    let limits = Some(Limits::new(10, 400_000, 3));
    c.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    c.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let one = format!("/v1/sqlite/databases/{}", d["id"].as_str().unwrap());
    let sql = async |sql: &str| n.ok("POST", &format!("{one}/query"), json!({ "sql": sql })).await;
    sql("CREATE TABLE t (a)").await;
    sql("INSERT INTO t VALUES (randomblob(200000))").await;
    let rewrite = async || {
        sql("UPDATE t SET a = randomblob(200000)").await;
        n.sqlite.engine.close(d["id"].as_str().unwrap()).await.unwrap();
        c.usage.flush().await;
    };
    for _ in 0..8 {
        rewrite().await;
    }
    let held = || c.catalog.held("usr_a").unwrap();
    assert!(held().all_bytes > 1_200_000 && held().stored_bytes < 400_000, "{:?}", held());
    let history = async || n.ok("GET", &one, Value::Null).await["history_ms"].clone();
    assert_eq!(history().await, Value::Null);
    // (Off, until it's switched on.)
    c.housekeeping().await.unwrap();
    assert_eq!(history().await, Value::Null);
    let (status, no) = n.call("POST", "/v1/sqlite/databases", json!({ "name": "b" })).await;
    assert_eq!((status, &no["code"]), (StatusCode::CONFLICT, &json!("limit_reached")), "{no}");
    // (All of it is minutes old at most.)
    c.cut_history(Some(tenant_control::Cuts { grace_ms: 0, reach: vec![0] }));
    // (It is found when it's next used.)
    rewrite().await;
    c.housekeeping().await.unwrap();
    assert_eq!(history().await, 0);
    rewrite().await;

    let room = async {
        while history().await != Value::Null {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            // (As if it slept, and a day went by.)
            c.catalog.sql().execute("UPDATE databases SET last_used_ms = 1", ()).unwrap();
            c.catalog.sql().execute("DELETE FROM jobs WHERE name = 'garbage'", ()).unwrap();
            c.housekeeping().await.unwrap();
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), room).await.expect("there is room again");
    assert!(held().all_bytes < 1_200_000, "{:?}", held());
    assert_eq!(count(&n, d["id"].as_str().unwrap()).await, 1);
}

/// An account whose database is written over and over, and never closes, fills no more than so many times what it may store:
/// then nothing is written until there is room. What makes room helps at once.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_that_rewrites_without_end_is_stopped() {
    use tenant_control::{Allowance, Limits, Payer};
    let shared = common::Shared::new("sqlite_stopped");
    let n = shared.node_with("test", std::time::Duration::from_secs(600)).await;
    let c = &n.sqlite.control;
    // (8 MB with its history until nothing new is made, and 16 until nothing is written.)
    let limits = Some(Limits::new(10, 4_000_000, 2));
    c.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    c.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    let all = "/v1/sqlite/databases";
    let make = async |name: &str| n.ok("POST", all, json!({ "name": name })).await["id"].as_str().unwrap().to_string();
    let (a, b) = (make("a").await, make("b").await);
    let sql = async |id: &str, sql: &str| n.call("POST", &format!("{all}/{id}/query"), json!({ "sql": sql })).await;
    let rewrite = "UPDATE t SET a = randomblob(2000000)";
    // Until it's refused, a minute after the other.
    let fill = async |id: &str| {
        for i in 0..60 {
            let (status, said) = sql(id, rewrite).await;
            c.usage.flush().await;
            if status != StatusCode::OK {
                return (i, said);
            }
        }
        panic!("nothing stops it: {:?}", c.catalog.held("usr_a"));
    };
    for id in [&a, &b] {
        assert_eq!(sql(id, "CREATE TABLE t (a)").await.0, StatusCode::OK);
        assert_eq!(sql(id, "INSERT INTO t VALUES (randomblob(1000))").await.0, StatusCode::OK);
    }
    let (times, said) = fill(&a).await;
    assert!(n.sqlite.engine.is_open(&a) && times >= 5, "after {times} times 2 MB: {said}");
    assert!(said["sqlite_code"].as_str().unwrap().starts_with("SQLITE_READONLY") && said["error"].as_str().unwrap().contains("keep a shorter history"), "{said}");
    // Its data is small, and that is what the page says of it, beside all that there is.
    let account = n.ok("GET", &format!("{all}/{a}/usage"), Value::Null).await["account"].clone();
    let is = |k: &str| account[k].as_i64().unwrap();
    assert!(is("stored_bytes") < 4_000_000 && is("all_bytes") >= 16_000_000 && is("max_all_bytes") == 8_000_000 && is("stops_at_bytes") == 16_000_000, "{account}");
    // Reading goes on, and nothing else that writes does, in any of its databases.
    assert_eq!(sql(&a, "SELECT length(a) FROM t").await.1["results"][0]["rows"], json!([[2_000_000]]));
    c.usage.flush().await;
    sql(&b, "SELECT 1").await;
    c.usage.flush().await;
    for (id, write) in [(&a, "DELETE FROM t"), (&a, "DROP TABLE t"), (&b, "INSERT INTO t VALUES (1)")] {
        assert_eq!(sql(id, write).await.0, StatusCode::BAD_REQUEST, "{write}");
    }
    assert_eq!(n.call("POST", all, json!({ "name": "c" })).await.0, StatusCode::CONFLICT);

    // A shorter history helps at once.
    n.ok("PATCH", &format!("{all}/{a}"), json!({ "history_days": 0 })).await;
    assert_eq!(sql(&a, rewrite).await.0, StatusCode::OK, "{:?}", c.catalog.held("usr_a"));
    // (And a minute later, by what it has in memory.)
    c.usage.flush().await;
    assert_eq!(sql(&a, rewrite).await.0, StatusCode::OK, "{:?}", c.catalog.held("usr_a"));
    // And so does deleting one for good, while its being in the trash doesn't.
    fill(&b).await;
    n.ok("DELETE", &format!("{all}/{b}"), Value::Null).await;
    // (The other one may count a little less by now than when this one was refused.)
    sql(&a, "SELECT 1").await;
    c.usage.flush().await;
    let held = c.catalog.held("usr_a").unwrap();
    assert!(held.all_bytes > 10_000_000, "{held:?}");
    assert_eq!(n.call("POST", all, json!({ "name": "c" })).await.0, StatusCode::CONFLICT);
    let (status, no) = n.call("DELETE", &format!("{all}/{a}/trash"), Value::Null).await;
    assert_eq!((status, &no["code"]), (StatusCode::CONFLICT, &json!("not_deleted")));
    assert_eq!(n.call("DELETE", &format!("{all}/{b}/trash"), Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(n.call("POST", &format!("{all}/{b}/undelete"), Value::Null).await.0, StatusCode::NOT_FOUND);
    assert_eq!(sql(&a, rewrite).await.0, StatusCode::OK, "{:?}", c.catalog.held("usr_a"));
    n.ok("POST", all, json!({ "name": "c" })).await;
}

/// A node that doesn't know what a newer release stored of a database can't tell what its branches share with it. So the purge waits for
/// one that does; and what the branch has is there before and after.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_waits_for_a_node_that_knows_what_is_stored() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1), (2)" }] })).await;
    let branch = n.ok("POST", &format!("{one}/branches"), json!({ "name": "b" })).await["id"].as_str().unwrap().to_string();
    n.ok("DELETE", &one, Value::Null).await;
    let control = &n.sqlite.control;
    control.catalog.sql().execute("UPDATE databases SET purge_ms = 1 WHERE id = ?1", [id]).unwrap();
    let (objects, manifest) = (control.log.objects(), format!("dblog/t/{}/manifest.json", control.catalog.find(id).unwrap().unwrap().tenant));
    let known = objects.get(&manifest).await.unwrap().unwrap();
    let mut newer: Value = serde_json::from_slice(&known).unwrap();
    newer["v"] = json!(2);
    let newer: Vec<u8> = serde_json::to_vec(&newer).unwrap();
    objects.put(&manifest, newer.clone().into()).await.unwrap();
    for _ in 0..2 {
        control.housekeeping().await.unwrap();
        assert!(control.catalog.find(id).unwrap().is_some(), "it is still to be purged");
        assert_eq!(objects.get(&manifest).await.unwrap().unwrap(), newer);
        assert_eq!(count(&n, &branch).await, 2);
    }
    // As the node that knows it finds it.
    objects.put(&manifest, known).await.unwrap();
    control.housekeeping().await.unwrap();
    assert!(control.catalog.find(id).unwrap().is_none());
    assert_eq!(count(&n, &branch).await, 2);
}

/// Whatever is asked of a database that a newer release wrote: the answer is to try again, and not that something is wrong.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_newer_release_wrote_is_told_as_something_that_passes() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    let one = format!("/v1/sqlite/databases/{id}");
    let control = &n.sqlite.control;
    let (objects, manifest) = (control.log.objects(), format!("dblog/t/{}/manifest.json", control.catalog.find(id).unwrap().unwrap().tenant));
    let mut newer: Value = serde_json::from_slice(&objects.get(&manifest).await.unwrap().unwrap()).unwrap();
    newer["v"] = json!(2);
    objects.put(&manifest, serde_json::to_vec(&newer).unwrap().into()).await.unwrap();
    for (path, body) in [("query", json!({ "sql": "SELECT 1" })), ("branches", json!({}))] {
        let (status, v) = n.call("POST", &format!("{one}/{path}"), body).await;
        assert_eq!((status, &v["code"]), (StatusCode::SERVICE_UNAVAILABLE, &json!("busy")), "{path}: {v}");
        assert!(v["error"].as_str().unwrap().contains("try again"), "{path}: {v}");
    }
}

/// A pass that couldn't look at anything, because a newer release wrote the collection's book, doesn't say that all is well.
#[tokio::test(flavor = "multi_thread")]
async fn a_collection_that_looked_at_nothing_ends_no_alarm() {
    let n = Node::start().await;
    let (control, book) = (&n.sqlite.control, "dblog/gc/book.zst");
    let objects = control.log.objects();
    let sql = |q: &str| control.catalog.sql().execute(q, ()).unwrap();
    let due = "INSERT INTO jobs (name, at_ms) VALUES ('garbage_next', 1) ON CONFLICT (name) DO UPDATE SET at_ms = 1";
    sql("INSERT INTO jobs (name, at_ms) VALUES ('garbage_stopped', 5)");
    // `{"v":2}`, in one block of zstd's that isn't packed.
    let newer = [&[0x28, 0xb5, 0x2f, 0xfd, 0x20, 7, 7 << 3 | 1, 0, 0][..], br#"{"v":2}"#].concat();
    objects.put(book, newer.into()).await.unwrap();
    sql(due);
    control.housekeeping().await.unwrap();
    assert_eq!(control.catalog.garbage_stopped_ms().unwrap(), Some(5));
    // One that did look ends it.
    objects.delete(book).await.unwrap();
    sql(due);
    control.housekeeping().await.unwrap();
    assert_eq!(control.catalog.garbage_stopped_ms().unwrap(), None);
}
