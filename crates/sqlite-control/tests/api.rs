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

/// Usage is counted for who used something, purging takes everything of a database with it, and
/// garbage is collected only after there was something to.
#[tokio::test(flavor = "multi_thread")]
async fn housekeeping_purges_and_then_has_nothing_to_do() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let id = d["id"].as_str().unwrap();
    n.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    n.sqlite.control.usage.flush().await;
    assert_eq!(n.sqlite.control.usage.pending(), 0);
    let u = n.ok("GET", &format!("/v1/sqlite/databases/{id}/usage?days=2"), Value::Null).await;
    assert_eq!((&u["queries"], &u["commits"], &u["by_day"][0]["wakes"]), (&json!(1), &json!(1), &json!(1)));
    assert!(n.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await["last_used_ms"].is_i64());

    n.ok("DELETE", &format!("/v1/sqlite/databases/{id}"), Value::Null).await;
    n.sqlite.control.housekeeping().await.unwrap();
    assert!(n.sqlite.control.catalog.find(id).unwrap().is_some(), "still in its days");
    n.sqlite.control.catalog.sql().execute("UPDATE databases SET purge_ms = 1", ()).unwrap();
    n.sqlite.control.housekeeping().await.unwrap();
    assert!(n.sqlite.control.catalog.find(id).unwrap().is_none());
    for t in ["tokens", "usage_days"] {
        assert_eq!(n.sqlite.control.catalog.sql().query_row(&format!("SELECT COUNT(*) FROM {t}"), (), |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
    }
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
    use tenant_control::{Allowance, Held, Limits};
    let n = Node::start().await;
    let limits = Some(Limits { databases: 2, stored_bytes: 2_000_000 });
    n.sqlite.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, elsewhere: Held::default() }))));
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
    assert_eq!(sql(a, "INSERT INTO t VALUES (randomblob(3000000))").await.0, StatusCode::OK);
    n.sqlite.control.usage.flush().await;
    let (status, full) = sql(a, "INSERT INTO t VALUES (randomblob(3000000))").await;
    assert!(status == StatusCode::BAD_REQUEST && full.to_string().contains("may not grow"), "{status} {full}");
    refused(make().await);
    assert_eq!(sql(a, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"], json!([[1]]));
    // (A branch shares what it began with: it counts what it grew by. Its bill has none of that before it closes.)
    let day = |id: &str| n.sqlite.control.usage.totals(id, 1).unwrap().storage_bytes;
    let had = n.sqlite.control.catalog.held("usr_a").unwrap().stored_bytes;
    assert!((3_000_000..4_000_000).contains(&had) && day(a) < 1_000_000, "{had} {}", day(a));
    // The other one's too, which is opened only now.
    let c = c["id"].as_str().unwrap();
    let (_, full) = sql(c, "CREATE TABLE t AS SELECT randomblob(1000000) AS a").await;
    assert!(full.to_string().contains("may not grow"), "{full}");
    // A restore is no new database. What was too much is a deleted one's then.
    n.ok("POST", &format!("{all}/{a}/restore"), json!({ "at_ms": then })).await;
    n.sqlite.control.usage.flush().await;
    assert_eq!(sql(a, "INSERT INTO t VALUES (randomblob(100000))").await.0, StatusCode::OK);
}
