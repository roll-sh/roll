//! The HTTP API as its clients see it.

mod common;

use common::start;
use sqlite_server::Database;
use futures::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use std::net::SocketAddr;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

sqlite_worker::test_worker!(sqlite_worker::worker_main_with(crash));

/// `SELECT roll_probe('')` ends SQLite's process, as a bug in it would.
fn crash(_: &str) -> String {
    unsafe { std::ptr::read_volatile(std::ptr::without_provenance::<u8>(16)) }.to_string()
}

async fn send(at: SocketAddr, method: &str, path: &str, token: &str, kind: &str, body: Vec<u8>) -> (u16, Vec<u8>) {
    let r = reqwest::Client::new().request(method.parse().unwrap(), format!("http://{at}{path}")).bearer_auth(token).header("content-type", kind).body(body).send().await.unwrap();
    (r.status().as_u16(), r.bytes().await.unwrap().to_vec())
}

async fn post(at: SocketAddr, path: &str, token: &str, body: J) -> (u16, J) {
    let (status, body) = send(at, "POST", path, token, "application/json", body.to_string().into_bytes()).await;
    (status, serde_json::from_slice(&body).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&body))))
}

async fn query(at: SocketAddr, body: J) -> J {
    let (status, answer) = post(at, "/query", "full", body).await;
    assert_eq!(status, 200, "{answer}");
    answer["results"].clone()
}

fn execute(sql: &str) -> J {
    json!({ "type": "execute", "stmt": { "sql": sql } })
}

async fn pipeline(at: SocketAddr, baton: &J, requests: J) -> J {
    let (status, answer) = post(at, "/v3/pipeline", "full", json!({ "baton": baton, "requests": requests })).await;
    assert_eq!(status, 200, "{answer}");
    answer
}

#[tokio::test]
async fn plain_queries() {
    let (node, at) = start(|_| {}).await;
    let r = query(at, json!({ "statements": [
        { "sql": "CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT, n)" },
        { "sql": "INSERT INTO t(v, n) VALUES (:v, :n), ('b', 2)", "params": { "v": "a", "n": { "integer": "9223372036854775807" } } },
        { "sql": "SELECT * FROM t ORDER BY id" },
    ] })).await;
    assert_eq!((&r[1]["changes"], &r[1]["rows_written"], &r[1]["last_insert_rowid"]), (&json!(2), &json!(2), &json!("2")));
    assert_eq!(r[2]["columns"], json!([{ "name": "id", "type": "INTEGER" }, { "name": "v", "type": "TEXT" }, { "name": "n", "type": null }]));
    assert_eq!(r[2]["rows"], json!([[1, "a", { "integer": "9223372036854775807" }], [2, "b", 2]]));
    // Every value, exactly, both ways.
    let values = json!([null, 9007199254740992i64, { "integer": "-9007199254740993" }, 1.5, 1.0, { "real": "-inf" }, "é\"\u{0}", { "blob": "AAH/" }]);
    assert_eq!(query(at, json!({ "sql": "SELECT ?, ?, ?, ?, ?, ?, ?, ?", "params": values })).await[0]["rows"][0], values);
    // SQLite's own words, and nothing of a transaction that failed.
    let (status, e) = post(at, "/batch", "full", json!({ "statements": [{ "sql": "INSERT INTO t VALUES (3, 'c', 0)" }, { "sql": "INSERT INTO t VALUES (3, 'd', 0)" }] })).await;
    assert_eq!((status, e), (400, json!({ "error": "UNIQUE constraint failed: t.id", "code": "sql", "sqlite_code": "SQLITE_CONSTRAINT_PRIMARYKEY", "statement": 1 })));
    assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t" })).await[0]["rows"], json!([[2]]));
    for (token, body, status, code) in [
        ("nobody", json!({ "sql": "SELECT 1" }), 401, "unauthorized"),
        ("reader", json!({ "sql": "DELETE FROM t" }), 400, "sql"),
        ("full", json!({ "sql": "DELETE FROM t", "read_only": true }), 400, "sql"),
        ("full", json!({ "sql": "BEGIN" }), 400, "invalid"),
        ("full", json!({ "statements": [{ "sql": "COMMIT" }] }), 400, "invalid"),
        ("full", json!({ "statements": [{ "sql": "INSERT INTO t VALUES (9, 'kept?', 0)" }, { "sql": " -- the end\n/* of it */ commit" }] }), 400, "invalid"),
        ("full", json!({ "statements": [{ "sql": "INSERT INTO t VALUES (9, 'kept?', 0)" }, { "sql": "ROLLBACK" }] }), 400, "invalid"),
        ("full", json!({ "statements": [] }), 400, "invalid"),
        ("full", json!({ "sql": "SELECT ?", "params": [18446744073709551615u64] }), 400, "invalid"),
        ("full", json!({ "nothing": 1 }), 400, "invalid"),
    ] {
        let (s, e) = post(at, "/query", token, body.clone()).await;
        assert_eq!((s, e["code"].as_str().unwrap()), (status, code), "{body}: {e}");
    }
    assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t" })).await[0]["rows"], json!([[2]]));
    // Another token is another database.
    assert_eq!(post(at, "/query", "other", json!({ "sql": "SELECT * FROM t" })).await.1["error"], "no such table: t");
    // (Also the row that a failed transaction wrote before it failed.)
    assert_eq!(node.a.written.load(Relaxed), 4);
    assert!(node.a.read.load(Relaxed) >= 2);
}

/// A commit that isn't stored isn't told as done, also when the connection that made it is gone before the answer.
#[tokio::test]
async fn a_lost_connection_settles_what_it_said() {
    let (node, at) = start(|_| {}).await;
    query(at, json!({ "sql": "CREATE TABLE t(a)" })).await;
    let insert = json!({ "baton": null, "requests": [execute("INSERT INTO t VALUES (1)"), execute("SELECT roll_probe('')")] });
    let (status, a) = post(at, "/v3/pipeline", "full", insert.clone()).await;
    assert_eq!((status, &a["results"][0]["type"], &a["results"][1]["type"]), (200, &json!("ok"), &json!("error")), "{a}");
    assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t" })).await[0]["rows"], json!([[1]]));
    node.bucket.faults.lock().refused = 1.0;
    assert_eq!(post(at, "/v3/pipeline", "full", insert).await.0, 500);
}

/// What is read is counted, whatever becomes of it: a statement that fails, one whose client leaves, and whole files.
#[tokio::test]
async fn nobody_reads_for_free() {
    let (node, at) = start(|c| c.statement_time = Duration::from_secs(4)).await;
    let read = || node.a.read.load(Relaxed);
    let thousand = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)";
    query(at, json!({ "statements": [{ "sql": "CREATE TABLE t(a)" }, { "sql": format!("INSERT INTO t {thousand} SELECT i FROM n") }] })).await;
    let before = read();
    // It fails at the last row.
    assert_eq!(post(at, "/query", "full", json!({ "sql": "SELECT abs(CASE a WHEN 1000 THEN -9223372036854775807 - 1 ELSE a END) FROM t" })).await.0, 400);
    assert!(read() - before >= 1000, "{}", read() - before);
    // Its time is over.
    let (before, endless) = (read(), json!({ "sql": "SELECT count(*) FROM t a, t b, t c, t d" }));
    assert_eq!(post(at, "/query", "full", endless.clone()).await.0, 400);
    assert!(read() - before > 10_000, "{}", read() - before);
    // Its client leaves. (The database is kept awake, so that the statement has begun by then.)
    let awake = node.a.open().await.unwrap().connect().await.unwrap();
    let worked = || node.a.worked.load(Relaxed);
    let before = worked();
    assert!(tokio::time::timeout(Duration::from_millis(2500), post(at, "/query", "full", endless)).await.is_err());
    // (Nobody says how many rows it had read: its working time counts.)
    let gone = async { while worked() - before < 100_000 { tokio::time::sleep(Duration::from_millis(10)).await } };
    let counted = tokio::time::timeout(Duration::from_secs(5), gone).await;
    assert!(counted.is_ok(), "a statement whose client left was counted as {} us of work", worked() - before);
    drop(awake);
    for format in ["sqlite", "sql"] {
        let before = read();
        assert_eq!(send(at, "GET", &format!("/dump?format={format}"), "full", "", vec![]).await.0, 200);
        assert!(read() - before >= 100, "{format}: {}", read() - before);
    }
}

const COUNTS: &str = "SELECT last_insert_rowid(), changes(), total_changes()";

/// A client that goes on after a pause with the baton it had, as Python's do, gets another stream if that's no different from the one
/// it had. If a transaction, a setting, a temporary table or stored SQL went with that, it's an error: on this node or another.
#[tokio::test]
async fn a_client_that_pauses_goes_on() {
    let (_node, at) = start(|c| c.stream_idle = Duration::from_millis(500)).await;
    let (_other, elsewhere) = start(|_| {}).await;
    for at in [at, elsewhere] {
        query(at, json!({ "sql": "CREATE TABLE t(n)" })).await;
    }
    let cursor = async |baton: &J, sql: &[&str]| {
        let steps: Vec<J> = sql.iter().map(|sql| json!({ "stmt": { "sql": sql } })).collect();
        let (_, body) = send(at, "POST", "/v3/cursor", "full", "", json!({ "baton": baton, "batch": { "steps": steps } }).to_string().into_bytes()).await;
        serde_json::from_slice::<J>(body.split(|b| *b == b'\n').next().unwrap()).unwrap()["baton"].clone()
    };
    let left = async |sql: &[&str]| pipeline(at, &J::Null, sql.iter().map(|sql| execute(sql)).collect()).await["baton"].clone();
    let long = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 200) SELECT printf('%01000d', i) FROM s";
    let two = ["INSERT INTO t VALUES (1), (2)", "INSERT INTO t VALUES (3)"];
    let goes_on = [
        (left(&["SELECT * FROM t"]).await, [0, 0, 0]),
        (left(&["PRAGMA foreign_keys"]).await, [0, 0, 0]),
        (left(&two).await, [3, 1, 3]),
        (cursor(&left(&["BEGIN", two[0]]).await, &["COMMIT", "SELECT 1"]).await, [5, 2, 2]),
        // (Its name was said when it had only begun.)
        (cursor(&left(&["DELETE FROM t WHERE n = 3"]).await, &[long, "SELECT 1"]).await, [0, 1, 1]),
    ];
    let is_over = [
        left(&["BEGIN"]).await,
        left(&["SAVEPOINT a"]).await,
        left(&["PRAGMA foreign_keys = OFF"]).await,
        left(&["PRAGMA case_sensitive_like(1)", "SELECT 1"]).await,
        left(&["PRAGMA auto_vacuum = FULL"]).await,
        left(&["CREATE TEMP TABLE mine(n)"]).await,
        left(&["CREATE TEMP VIEW mine AS SELECT 1"]).await,
        left(&["CREATE TEMP TRIGGER mine AFTER INSERT ON t BEGIN SELECT 1; END"]).await,
        cursor(&J::Null, &["PRAGMA foreign_keys = OFF", "SELECT 1"]).await,
        cursor(&J::Null, &["BEGIN", "SELECT 1"]).await,
        // (Its name was said before its second step ran.)
        cursor(&J::Null, &[long, "PRAGMA foreign_keys = OFF"]).await,
        cursor(&J::Null, &[long, "WITH a AS (SELECT 1) INSERT INTO t SELECT 5 FROM a"]).await,
        pipeline(at, &J::Null, json!([{ "type": "store_sql", "sql_id": 1, "sql": "SELECT 1" }])).await["baton"].clone(),
    ];
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for at in [at, elsewhere] {
        for (i, (baton, counts)) in goes_on.iter().enumerate() {
            let a = pipeline(at, baton, json!([execute(COUNTS), execute("INSERT INTO t VALUES (9)")])).await;
            let said: Vec<i64> = a["results"][0]["response"]["result"]["rows"][0].as_array().unwrap_or_else(|| panic!("{i}: {a}")).iter().map(|v| v["value"].as_str().unwrap().parse().unwrap()).collect();
            assert_eq!((&said[..], &a["results"][1]["type"]), (&counts[..], &json!("ok")), "{i}: {a}");
        }
        for (i, baton) in is_over.iter().enumerate() {
            let (status, e) = post(at, "/v3/pipeline", "full", json!({ "baton": baton, "requests": [execute("INSERT INTO t VALUES (0)")] })).await;
            assert_eq!((status, &e["code"]), (400, &json!("STREAM_EXPIRED")), "{i}: {e}");
        }
        assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t WHERE n = 0" })).await[0]["rows"], json!([[0]]));
    }
}

/// The same on a WebSocket, whose streams give their connections back while nobody uses them.
#[tokio::test]
async fn a_socket_that_pauses_goes_on() {
    let (node, at) = start(|c| c.stream_idle = Duration::from_millis(500)).await;
    query(at, json!({ "sql": "CREATE TABLE t(n)" })).await;
    let mut ws = socket(at, "full").await;
    hear(&mut ws).await;
    let on = |stream: usize, sql: &str| json!({ "type": "execute", "stream_id": stream, "stmt": { "sql": sql } });
    for (i, sql) in ["INSERT INTO t VALUES (1), (2)", "PRAGMA foreign_keys = OFF", "CREATE TEMP TABLE mine(n)", "BEGIN"].iter().enumerate() {
        ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": i })).await;
        assert_eq!(ask(&mut ws, 2, on(i, sql)).await["type"], "response_ok", "{sql}");
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // (Nothing was open here, so the database may have been elsewhere.)
    node.a.lease.store(2, Relaxed);
    let row = ask(&mut ws, 3, on(0, COUNTS)).await["response"]["result"]["rows"][0].clone();
    assert_eq!([&row[0]["value"], &row[1]["value"], &row[2]["value"]], ["2", "2", "2"]);
    for (i, code) in [(1, "STREAM_EXPIRED"), (2, "STREAM_EXPIRED"), (3, "TRANSACTION_CLOSED")] {
        for _ in 0..2 {
            assert_eq!(ask(&mut ws, 4, on(i, "INSERT INTO t VALUES (0)")).await["error"]["code"], code, "{i}");
        }
    }
    assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t" })).await[0]["rows"], json!([[2]]));
}

/// A baton that was used is worth a stream beside the one it was, which keeps its transaction. One from within a transaction, and
/// what nobody was given, is worth nothing.
#[tokio::test]
async fn an_old_or_made_up_baton_reaches_no_stream() {
    let (node, at) = start(|c| c.writer_idle = Duration::from_secs(60)).await;
    let first = pipeline(at, &J::Null, json!([execute("CREATE TABLE t(n)")])).await;
    let second = pipeline(at, &first["baton"], json!([execute("BEGIN"), execute("INSERT INTO t VALUES (1)")])).await;
    let a = pipeline(at, &first["baton"], json!([execute("SELECT count(*) FROM t"), execute("ROLLBACK")])).await;
    assert_eq!((&a["results"][0]["response"]["result"]["rows"][0][0]["value"], &a["results"][1]["type"]), (&json!("0"), &json!("error")));
    let third = pipeline(at, &second["baton"], json!([execute("INSERT INTO t VALUES (2)")])).await;
    let refused = async |token: &str, baton: &J| {
        let (status, e) = post(at, "/v3/pipeline", token, json!({ "baton": baton, "requests": [execute("COMMIT")] })).await;
        assert_eq!((status, &e["code"]), (400, &json!("STREAM_EXPIRED")), "{token} {baton}: {e}");
    };
    refused("full", &second["baton"]).await;
    refused("other", &third["baton"]).await;
    refused("reader", &third["baton"]).await;
    for made_up in ["", ".", "x", "x.1.2", "x.1.2.3.4", "x.a.b.c", "x.1.2.99999999999999999999", "x.5.-3.7", "x.0.2.1", "x.0.0.9223372036854775807", "x.0.0.-9223372036854775808"] {
        refused("full", &json!(made_up)).await;
    }
    pipeline(at, &third["baton"], json!([execute("COMMIT")])).await;
    // (The largest that is one. What is written is counted all the same.)
    let before = node.a.written.load(Relaxed);
    pipeline(at, &json!("x.9223372036854775807.1.9007199254740991"), json!([execute("INSERT INTO t VALUES (3), (4)")])).await;
    assert_eq!(node.a.written.load(Relaxed) - before, 2);
    assert_eq!(query(at, json!({ "sql": "SELECT group_concat(n) FROM t" })).await[0]["rows"], json!([["1,2,3,4"]]));
}

#[tokio::test]
async fn hrana_over_http() {
    let (node, at) = start(|c| {
        c.stream_idle = Duration::from_secs(8);
        c.writer_idle = Duration::from_millis(4000);
        c.answer_bytes = 1 << 20;
    })
    .await;
    for path in ["/v2", "/v3", "/v3-protobuf"] {
        assert_eq!(send(at, "GET", path, "", "", vec![]).await.0, 200, "{path}");
    }
    let a = pipeline(at, &J::Null, json!([
        { "type": "sequence", "sql": "CREATE TABLE t(n INTEGER UNIQUE); INSERT INTO t VALUES (1)" },
        { "type": "store_sql", "sql_id": 7, "sql": "SELECT n, 0.5, x'0001ff', 'x', NULL FROM t" },
        { "type": "execute", "stmt": { "sql_id": 7 } },
        { "type": "describe", "sql": "INSERT INTO t VALUES (?1)" },
        { "type": "get_autocommit" },
        execute("INSERT INTO t VALUES (1)"),
        { "type": "close" },
        execute("SELECT 1"),
    ])).await;
    assert_eq!(a["baton"], J::Null);
    let r = &a["results"];
    assert_eq!(r[2]["response"]["result"]["rows"][0], json!([{ "type": "integer", "value": "1" }, { "type": "float", "value": 0.5 }, { "type": "blob", "base64": "AAH/" }, { "type": "text", "value": "x" }, { "type": "null" }]));
    assert_eq!(r[2]["response"]["result"]["cols"][0], json!({ "name": "n", "decltype": "INTEGER" }));
    assert_eq!(r[3]["response"]["result"], json!({ "params": [{ "name": "?1" }], "cols": [], "is_explain": false, "is_readonly": false }));
    assert_eq!(r[4]["response"]["is_autocommit"], true);
    assert_eq!(r[5]["error"], json!({ "message": "UNIQUE constraint failed: t.n", "code": "SQLITE_CONSTRAINT", "extended_code": "SQLITE_CONSTRAINT_UNIQUE" }));
    assert_eq!((&r[6]["type"], &r[7]["type"]), (&json!("ok"), &json!("error")));

    // A transaction over several requests; its baton changes each time, is good once, and only for its own token.
    let a = pipeline(at, &J::Null, json!([execute("BEGIN IMMEDIATE"), execute("INSERT INTO t VALUES (2)")])).await;
    let (status, _) = post(at, "/v3/pipeline", "other", json!({ "baton": a["baton"], "requests": [] })).await;
    assert_eq!(status, 400);
    let b = pipeline(at, &a["baton"], json!([execute("INSERT INTO t VALUES (3)")])).await;
    assert_ne!(a["baton"], b["baton"]);
    assert_eq!(post(at, "/v3/pipeline", "full", json!({ "baton": a["baton"], "requests": [] })).await.1["code"], "STREAM_EXPIRED");
    pipeline(at, &b["baton"], json!([execute("COMMIT"), { "type": "close" }])).await;
    assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM t" })).await[0]["rows"], json!([[3]]));

    // One whose client is away loses the write lock soon, and says so.
    let gone = pipeline(at, &J::Null, json!([execute("BEGIN IMMEDIATE"), execute("INSERT INTO t VALUES (4)")])).await;
    query(at, json!({ "sql": "INSERT INTO t VALUES (5)" })).await;
    assert_eq!(post(at, "/v3/pipeline", "full", json!({ "baton": gone["baton"], "requests": [execute("COMMIT")] })).await.0, 400);
    assert_eq!(query(at, json!({ "sql": "SELECT group_concat(n) FROM t" })).await[0]["rows"], json!([["1,2,3,5"]]));

    // Steps under conditions, as libSQL's clients write a transaction.
    let batch = |second: &str| json!({ "steps": [
        { "stmt": { "sql": "BEGIN" } },
        { "stmt": { "sql": second }, "condition": { "type": "ok", "step": 0 } },
        { "stmt": { "sql": "COMMIT" }, "condition": { "type": "ok", "step": 1 } },
        { "stmt": { "sql": "ROLLBACK" }, "condition": { "type": "and", "conds": [{ "type": "not", "cond": { "type": "ok", "step": 2 } }, { "type": "not", "cond": { "type": "is_autocommit" } }] } },
    ] });
    let a = pipeline(at, &J::Null, json!([{ "type": "batch", "batch": batch("INSERT INTO t VALUES (1)") }, { "type": "batch", "batch": batch("INSERT INTO t VALUES (6) RETURNING n") }, { "type": "close" }])).await;
    let (failed, fine) = (&a["results"][0]["response"]["result"], &a["results"][1]["response"]["result"]);
    assert_eq!((&failed["step_errors"][1]["code"], &failed["step_results"][2], &failed["step_results"][3]["rows"]), (&json!("SQLITE_CONSTRAINT"), &J::Null, &json!([])));
    assert_eq!((&fine["step_results"][1]["rows"][0][0]["value"], &fine["step_results"][3], &fine["step_errors"]), (&json!("6"), &J::Null, &json!([null, null, null, null])));

    // A cursor's rows come as they're read, in lines, and more of them than one answer holds.
    let many = json!({ "baton": null, "batch": { "steps": [
        { "stmt": { "sql": "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 3000) SELECT i, printf('%0800d', i) FROM s" } },
        { "stmt": { "sql": "SELECT broken" } },
        { "stmt": { "sql": "SELECT 'last'" }, "condition": { "type": "error", "step": 1 } },
    ] } });
    let (status, body) = send(at, "POST", "/v3/cursor", "full", "application/json", many.to_string().into_bytes()).await;
    let lines: Vec<J> = body.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(|l| serde_json::from_slice(l).unwrap()).collect();
    assert_eq!((status, lines.len()), (200, 1 + 1 + 3000 + 1 + 1 + 3));
    assert!(body.len() > 2 << 20);
    let kinds: Vec<_> = lines[3002..].iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["step_end", "step_error", "step_begin", "row", "step_end"]);
    pipeline(at, &lines[0]["baton"], json!([{ "type": "close" }])).await;
    // What isn't stored isn't said to be.
    node.bucket.faults.lock().refused = 1.0;
    let (status, e) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [execute("INSERT INTO t VALUES (99)")] })).await;
    assert_eq!((status, &e["code"]), (500, &json!("uncertain")), "{e}");
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn socket(at: SocketAddr, token: &str) -> Socket {
    let mut r = format!("ws://{at}/").into_client_request().unwrap();
    r.headers_mut().insert("sec-websocket-protocol", "hrana2, hrana3".parse().unwrap());
    let (mut ws, r) = tokio_tungstenite::connect_async(r).await.unwrap();
    assert_eq!(r.headers()["sec-websocket-protocol"], "hrana3");
    say(&mut ws, json!({ "type": "hello", "jwt": token })).await;
    ws
}

async fn say(ws: &mut Socket, m: J) {
    ws.send(Message::text(m.to_string())).await.unwrap();
}

async fn hear(ws: &mut Socket) -> J {
    match tokio::time::timeout(Duration::from_secs(20), ws.next()).await.expect("an answer").unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        Message::Close(c) => json!({ "closed": c.map(|c| c.reason.to_string()) }),
        other => panic!("{other:?}"),
    }
}

async fn ask(ws: &mut Socket, id: i32, request: J) -> J {
    say(ws, json!({ "type": "request", "request_id": id, "request": request })).await;
    let a = hear(ws).await;
    assert_eq!(a["request_id"], id, "{a}");
    a
}

/// What a batch read is told only under the lease it was read under, also if it broke off and its stream has no connection any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_breaks_off_is_not_told_after_a_move() {
    let (node, at) = start(|c| c.answer_bytes = 64 << 10).await;
    query(at, json!({ "sql": "CREATE TABLE t(n)" })).await;
    let step = |sql: &str| json!({ "stmt": { "sql": sql } });
    let slow = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 8000000) SELECT count(*) FROM s";
    // It ends as it should, has more to say than there is room for, or loses its connection.
    for (what, then) in [("whole", vec![]), ("too much", vec![step("SELECT 1"); 1000]), ("lost", vec![step("SELECT roll_probe('')")])] {
        let steps = [vec![step("SELECT count(*) FROM t"), step(slow)], then].concat();
        let batch = json!({ "type": "batch", "stream_id": 1, "batch": { "steps": steps } });
        let mut ws = socket(at, "full").await;
        hear(&mut ws).await;
        ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await;
        let request = json!({ "baton": null, "requests": [batch.clone(), { "type": "close" }] });
        let answers = async { tokio::join!(post(at, "/v3/pipeline", "full", request), ask(&mut ws, 2, batch)) };
        // Meanwhile other nodes have the database in between, and may change it.
        let moves = async {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                node.a.lease.fetch_add(1, Relaxed);
            }
        };
        let (http, on_ws) = tokio::select! {
            answers = answers => answers,
            () = moves => unreachable!(),
        };
        assert_eq!((http.0, &http.1["code"]), (500, &json!("uncertain")), "{what}: {}", http.1);
        assert_eq!(on_ws["error"]["code"], "uncertain", "{what}, on a WebSocket: {on_ws}");
    }
}

#[tokio::test]
async fn hrana_over_a_websocket() {
    let (node, at) = start(|c| {
        c.stream_idle = Duration::from_millis(300);
        c.writer_idle = Duration::from_millis(300);
    })
    .await;
    let mut no = socket(at, "nobody").await;
    assert_eq!(hear(&mut no).await["type"], "hello_error");
    assert!(hear(&mut no).await["closed"].is_string());

    let mut ws = socket(at, "full").await;
    assert_eq!(hear(&mut ws).await, json!({ "type": "hello_ok" }));
    let on = |stream: i32, mut r: J| {
        r["stream_id"] = stream.into();
        r
    };
    assert_eq!(ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await["type"], "response_ok");
    ask(&mut ws, 2, on(1, execute("CREATE TABLE t(n)"))).await;
    ask(&mut ws, 3, json!({ "type": "open_stream", "stream_id": 2 })).await;
    // One stream waits for the other's transaction, and the socket goes on.
    ask(&mut ws, 4, on(1, execute("BEGIN IMMEDIATE"))).await;
    say(&mut ws, json!({ "type": "request", "request_id": 5, "request": on(2, execute("INSERT INTO t VALUES (2)")) })).await;
    ask(&mut ws, 6, on(1, execute("INSERT INTO t VALUES (1)"))).await;
    say(&mut ws, json!({ "type": "request", "request_id": 7, "request": on(1, execute("COMMIT")) })).await;
    let mut ids = [hear(&mut ws).await, hear(&mut ws).await].map(|a| {
        assert_eq!(a["type"], "response_ok", "{a}");
        a["request_id"].as_i64().unwrap()
    });
    ids.sort();
    assert_eq!(ids, [5, 7]);
    // A cursor, some entries at a time.
    ask(&mut ws, 8, on(1, json!({ "type": "open_cursor", "cursor_id": 1, "batch": { "steps": [{ "stmt": { "sql": "SELECT n FROM t ORDER BY n" } }] } }))).await;
    let a = ask(&mut ws, 9, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 2 })).await;
    assert_eq!((a["response"]["entries"].as_array().unwrap().len(), &a["response"]["done"]), (2, &json!(false)));
    let a = ask(&mut ws, 10, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 100 })).await;
    assert_eq!((a["response"]["entries"].as_array().unwrap().len(), &a["response"]["done"]), (2, &json!(true)));
    ask(&mut ws, 11, json!({ "type": "close_cursor", "cursor_id": 1 })).await;

    // Its silence lets the database sleep, with no process left; the socket stays, and wakes it.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while node.a.awake().await || node.pool.running() > 0 {
        assert!(std::time::Instant::now() < until, "still awake");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let a = ask(&mut ws, 12, on(1, execute("SELECT count(*) FROM t"))).await;
    assert_eq!(a["response"]["result"]["rows"][0][0]["value"], "2");
    // A transaction that its client left is rolled back, and what comes after isn't run outside of it.
    ask(&mut ws, 13, on(1, execute("BEGIN IMMEDIATE"))).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    for id in [14, 15] {
        assert_eq!(ask(&mut ws, id, on(1, execute("INSERT INTO t VALUES (3)"))).await["error"]["code"], "TRANSACTION_CLOSED");
    }
    ask(&mut ws, 16, json!({ "type": "close_stream", "stream_id": 1 })).await;
    ask(&mut ws, 17, json!({ "type": "open_stream", "stream_id": 1 })).await;
    let a = ask(&mut ws, 18, on(1, execute("SELECT count(*) FROM t"))).await;
    assert_eq!(a["response"]["result"]["rows"][0][0]["value"], "2");
    // A token that's revoked stops at the next request, and with it a transaction: it doesn't go on when the token is good again.
    ask(&mut ws, 21, on(1, execute("BEGIN IMMEDIATE"))).await;
    *node.revoked.lock() = Some("full".into());
    assert_eq!(ask(&mut ws, 19, on(1, execute("SELECT 1"))).await["error"]["code"], "unauthorized");
    *node.revoked.lock() = None;
    assert_eq!(ask(&mut ws, 22, on(1, execute("INSERT INTO t VALUES (4)"))).await["error"]["code"], "TRANSACTION_CLOSED");
    // Breaking the protocol ends the socket.
    say(&mut ws, json!({ "type": "request", "request_id": 20, "request": { "type": "open_stream", "stream_id": 1 } })).await;
    assert_eq!(hear(&mut ws).await["closed"], "the stream 1 is open already");
}

/// A node that lost a database's lease tells nothing more of it on what is open: a stream, a cursor, a WebSocket.
#[tokio::test]
async fn a_database_that_moved_is_not_answered_for() {
    let (node, at) = start(|_| {}).await;
    query(at, json!({ "sql": "CREATE TABLE t(n)" })).await;
    let lease = |n| node.a.lease.store(n, Relaxed);
    let mut ws = socket(at, "full").await;
    hear(&mut ws).await;
    let select = json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT count(*) FROM t" } });
    ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await;
    assert_eq!(ask(&mut ws, 2, select.clone()).await["type"], "response_ok");
    let a = pipeline(at, &J::Null, json!([execute("BEGIN"), execute("SELECT * FROM t")])).await;
    // (Large rows, so that most of them are read after the first.)
    let rows = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 30) SELECT zeroblob(1000000) FROM s";
    let cursor = json!({ "baton": null, "batch": { "steps": [{ "stmt": { "sql": rows } }] } });
    let mut cursor = reqwest::Client::new().post(format!("http://{at}/v3/cursor")).bearer_auth("full").body(cursor.to_string()).send().await.unwrap().bytes_stream();
    let mut lines = cursor.next().await.unwrap().unwrap().to_vec();

    // Gone, and here again with another number: somebody else had it in between.
    lease(2);
    let (status, e) = post(at, "/v3/pipeline", "full", json!({ "baton": a["baton"], "requests": [execute("SELECT * FROM t")] })).await;
    assert_eq!((status, &e["code"]), (500, &json!("uncertain")), "{e}");
    while let Some(Ok(piece)) = cursor.next().await {
        lines.extend(piece);
    }
    let last: J = serde_json::from_slice(lines.split(|b| *b == b'\n').rfind(|l| !l.is_empty()).unwrap()).unwrap();
    assert_eq!((&last["type"], &last["error"]["code"]), (&json!("error"), &json!("uncertain")), "{last}");
    assert_eq!(ask(&mut ws, 3, select.clone()).await["error"]["code"], "uncertain");
    assert_eq!(hear(&mut ws).await["closed"], "the database moved to another node: connect again");
    assert!(ws.next().await.is_none_or(|end| end.is_err()));

    // A new connection is as good as any; one to a node that has no lease isn't.
    let mut ws = socket(at, "full").await;
    hear(&mut ws).await;
    ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await;
    assert_eq!(ask(&mut ws, 2, select.clone()).await["type"], "response_ok");
    lease(0);
    assert_eq!(ask(&mut ws, 3, select).await["error"]["code"], "uncertain");
}

#[tokio::test]
async fn a_database_out_and_in() {
    let (_, at) = start(|_| {}).await;
    let schema = "CREATE TABLE p(id INTEGER PRIMARY KEY AUTOINCREMENT, a TEXT, b, c AS (a || '!')); CREATE TABLE \"q \"\"q\"(k PRIMARY KEY, p REFERENCES p(id)) WITHOUT ROWID;
        CREATE VIRTUAL TABLE f USING fts5(body); CREATE INDEX i ON p(b); CREATE VIEW v AS SELECT a FROM p;
        CREATE TRIGGER tr AFTER INSERT ON p BEGIN UPDATE p SET b = b WHERE id = new.id; INSERT INTO f VALUES (new.a); END; PRAGMA user_version = 9;";
    let fill = "INSERT INTO p(a, b) VALUES ('it''s; -- \"x\"', x'00ff'), ('é', 1e300), ('', -9223372036854775807 - 1), (NULL, 0.1), (CAST(x'610062' AS TEXT), 9e999); DELETE FROM p WHERE a = 'é'; INSERT INTO \"q \"\"q\" VALUES ('k', 1);";
    let seq = |sql: &str| json!([{ "type": "sequence", "sql": sql }, { "type": "close" }]);
    let a = pipeline(at, &J::Null, seq(&format!("{schema}{fill}"))).await;
    assert_eq!(a["results"][0]["type"], "ok", "{a}");
    let look = json!({ "statements": [
        { "sql": "SELECT * FROM p" }, { "sql": "SELECT * FROM \"q \"\"q\"" }, { "sql": "SELECT rowid, body FROM f" }, { "sql": "SELECT * FROM sqlite_sequence" },
        { "sql": "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY name" }, { "sql": "PRAGMA user_version" }, { "sql": "PRAGMA integrity_check" },
    ] });
    let rows = |r: J| r.as_array().unwrap().iter().map(|r| r["rows"].clone()).collect::<Vec<_>>();
    let before = rows(query(at, look.clone()).await);
    assert_eq!(before[6], json!([["ok"]]));

    let (status, file) = send(at, "GET", "/dump", "reader", "", vec![]).await;
    assert!(status == 200 && file.starts_with(b"SQLite format 3\0"));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("d.db"), &file).unwrap();
    let real = rusqlite::Connection::open(dir.path().join("d.db")).unwrap();
    assert_eq!(real.query_row("SELECT count(*) FROM p", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
    let (_, sql) = send(at, "GET", "/dump?format=sql", "full", "", vec![]).await;
    // Plain SQLite reads the SQL too.
    rusqlite::Connection::open_in_memory().unwrap().execute_batch(std::str::from_utf8(&sql).unwrap()).unwrap();

    for (kind, body) in [("application/vnd.sqlite3", &file), ("application/sql", &sql)] {
        let (_, at) = start(|_| {}).await;
        let (status, answer) = send(at, "POST", "/import", "full", kind, body.clone()).await;
        assert_eq!(status, 200, "{kind}: {}", String::from_utf8_lossy(&answer));
        assert_eq!(rows(query(at, look.clone()).await), before, "{kind}");
        // A file only goes into a database without tables.
        if kind.ends_with('3') {
            assert_eq!(send(at, "POST", "/import", "full", kind, body.clone()).await.0, 409);
        }
    }

    // All of it or nothing, and never a file that's broken.
    let (_, at) = start(|_| {}).await;
    let mut broken = file.clone();
    broken[4096 + 5..4096 + 60].fill(0xee);
    for (kind, body, says) in [
        ("application/sql", b"CREATE TABLE t(n); INSERT INTO t VALUES (1); INSERT INTO nowhere VALUES (1);".to_vec(), "no such table: nowhere"),
        ("application/sql", b"CREATE TABLE t(n); ROLLBACK;".to_vec(), "ROLLBACK"),
        ("application/vnd.sqlite3", b"nonsense".to_vec(), "isn't a SQLite file"),
        ("application/vnd.sqlite3", broken, "damaged"),
        ("image/png", vec![], "Content-Type"),
    ] {
        let (status, e) = send(at, "POST", "/import", "full", kind, body).await;
        assert!(status == 400 && String::from_utf8_lossy(&e).contains(says), "{says}: {status} {}", String::from_utf8_lossy(&e));
        assert_eq!(query(at, json!({ "sql": "SELECT count(*) FROM sqlite_schema" })).await[0]["rows"], json!([[0]]), "{says}");
    }
    assert_eq!(send(at, "POST", "/import", "reader", "application/sql", b"CREATE TABLE t(n);".to_vec()).await.0, 403);
}

#[tokio::test]
async fn what_is_too_much_is_refused() {
    let (_, at) = start(|c| {
        c.body_bytes = 1 << 20;
        c.answer_bytes = 1 << 20;
        c.statement_time = Duration::from_secs(3);
        c.requests.database = 3;
    })
    .await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "SELECT ?", "params": ["x".repeat(2 << 20)] })).await.0, 413);
    let big = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 100000) SELECT printf('%0100d', i) FROM s";
    let r = query(at, json!({ "sql": big })).await;
    assert_eq!(r[0]["truncated"], true);
    let a = pipeline(at, &J::Null, json!([execute(big), { "type": "close" }])).await;
    assert_eq!(a["results"][0]["error"]["code"], "SQLITE_TOOBIG");
    let forever = json!({ "sql": "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s" });
    let all = futures::future::join_all((0..6).map(|_| post(at, "/query", "full", forever.clone()))).await;
    assert_eq!(post(at, "/query", "other", json!({ "sql": "SELECT 1" })).await.0, 200);
    let codes: Vec<_> = all.iter().map(|(_, e)| e["code"].as_str().unwrap()).collect();
    assert_eq!((codes.iter().filter(|c| **c == "sql").count(), codes.iter().filter(|c| **c == "busy").count()), (3, 3), "{codes:?}");
}
