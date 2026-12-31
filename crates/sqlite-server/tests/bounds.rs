//! What clients can't take from a node, from each other, or from the truth. (From the review of 2026-12-26.) Memory is counted, so
//! the tests take turns.

mod common;

use common::start;
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use sqlite_server::*;
use sqlite_worker::{Db, Pool, Program, Share, Who};
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

sqlite_worker::test_worker!();

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    PEAK.fetch_max(NOW.fetch_add(n, Relaxed) + n, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        grew(n);
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn mark() -> usize {
    let now = NOW.load(Relaxed);
    PEAK.store(now, Relaxed);
    now
}

fn peak_since(mark: usize) -> usize {
    PEAK.load(Relaxed).saturating_sub(mark) >> 20
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const LIKE: &str = "SELECT replace(hex(zeroblob(4000000)), '0', 'a') LIKE '%' || replace(hex(zeroblob(20000)), '0', 'a') || 'b'";

async fn post(at: SocketAddr, path: &str, token: &str, body: J) -> (u16, J) {
    let r = reqwest::Client::new().post(format!("http://{at}{path}")).bearer_auth(token).body(body.to_string()).send().await.unwrap();
    let status = r.status().as_u16();
    let body = r.bytes().await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(J::Null))
}

fn execute(sql: &str) -> J {
    json!({ "type": "execute", "stmt": { "sql": sql } })
}

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn socket(at: SocketAddr) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut r = format!("ws://{at}/").into_client_request().unwrap();
    r.headers_mut().insert("sec-websocket-protocol", "hrana3".parse().unwrap());
    Ok(tokio_tungstenite::connect_async(r).await?.0)
}

/// Nothing is said to be done that isn't stored, whatever came after it in the same request.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_answered_is_stored() {
    let _turn = TURN.lock().await;
    // (For the second statement of the pipeline, which never ends by itself. The first of all has its process to start.)
    let (node, at) = start(|c| c.statement_time = Duration::from_secs(3)).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let before = node.a.store.snapshot().unwrap().version();
    node.bucket.faults.lock().refused = 1.0;
    let (status, a) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [execute("INSERT INTO t VALUES (1)"), execute(LIKE)] })).await;
    let stored = node.a.store.snapshot().unwrap().version() > before;
    println!("settle: {status}, the insert: {}, stored: {stored}", a["results"][0]["type"]);
    assert!(stored || a["results"][0]["type"] != "ok", "acknowledged, and not in object storage");
}

/// The same when the stream gave its connection back in between: it answers for all that it had.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_stream_did_before_it_gave_its_connection_back_is_stored() {
    let _turn = TURN.lock().await;
    let many = json!({ "type": "batch", "batch": { "steps": vec![json!({ "stmt": { "sql": "SELECT 1" } }); 1000] } });
    // (The batch's answer is more than there is room for.)
    let (node, at) = start(|c| c.answer_bytes = 64 << 10).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let pipeline = json!({ "baton": null, "requests": [execute("INSERT INTO t VALUES (1)"), many, { "type": "close" }] });
    let (status, a) = post(at, "/v3/pipeline", "full", pipeline.clone()).await;
    let errors = a["results"][1]["response"]["result"]["step_errors"].as_array().unwrap();
    let failed = errors.iter().position(|e| !e.is_null()).unwrap();
    println!("settle: {status}, a batch of 1,000 steps stopped at {failed}: {}", errors[failed]);
    assert!(status == 200 && failed > 100 && errors[failed]["code"] == "SQLITE_TOOBIG" && a["results"][2]["type"] == "ok", "{status}");
    node.bucket.faults.lock().refused = 1.0;
    assert_eq!(post(at, "/v3/pipeline", "full", pipeline).await.0, 500);
}

/// "Try again" is said only where nothing was done: not by a batch of which some was committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_committed_never_says_try_again() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    // Other connections of the database hold its room for answers over 128 KB.
    let db = node.a.open().await.unwrap();
    let bounds = sqlite_worker::Bounds { read_only: true, time_ms: 1000, answer_bytes: 32 << 20, truncate: false };
    let mut held = vec![];
    loop {
        let mut c = db.connect().await.unwrap();
        match c.execute(sqlite_worker::Statement::new("SELECT randomblob(1000000)", vec![]), bounds).await {
            Ok(a) => held.push((a, c)),
            Err(_) => break,
        }
    }
    let step = |sql: &str| json!({ "stmt": { "sql": sql } });
    let steps = [step("INSERT INTO t VALUES (1)"), step("SELECT randomblob(30000)"), step("SELECT randomblob(30000)"), step("SELECT 1"), step("SELECT 2")];
    // As one request, as a cursor, and as requests of a pipeline.
    let (status, a) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [{ "type": "batch", "batch": { "steps": steps } }, { "type": "close" }] })).await;
    println!("batch: {status} {}", a["results"][0]["response"]["result"]["step_errors"]);
    let result = &a["results"][0]["response"]["result"];
    let failed = result["step_errors"].as_array().unwrap().iter().position(|e| !e.is_null()).unwrap();
    assert!(result["step_results"][0]["affected_row_count"] == 1 && failed > 0, "{a}");
    assert_eq!(result["step_errors"][failed]["code"], "NOT_RUN");
    let r = reqwest::Client::new().post(format!("http://{at}/v3/pipeline")).bearer_auth("full");
    let r = r.body(json!({ "baton": null, "requests": [execute("INSERT INTO t VALUES (1)"), execute("SELECT randomblob(200000)"), execute("SELECT 1")] }).to_string()).send().await.unwrap().text().await.unwrap();
    println!("pipeline: {}", &r[..r.len().min(900)]);
    assert!(r.contains("affected_row_count\":1") && !r.contains("busy") && !r.contains("try again"), "{r}");
    held.clear();
    let (_, n) = post(at, "/query", "full", json!({ "sql": "SELECT count(*) FROM t" })).await;
    assert_eq!(n["results"][0]["rows"], json!([[2]]));
}

/// After a COMMIT whose end isn't known, nothing says that the transaction was rolled back.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_may_be_kept_is_never_called_rolled_back() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|c| c.statement_time = Duration::from_secs(4)).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(b)" })).await.0, 200);
    let mut ws = with_stream(at).await;
    let on = |sql: &str| json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": sql } });
    ask(&mut ws, 2, on("BEGIN IMMEDIATE")).await;
    // (So large that its pages are handed over before the commit, which then waits for storage longer than a statement may.)
    assert_eq!(ask(&mut ws, 3, on("INSERT INTO t VALUES (randomblob(15000000))")).await["type"], "response_ok");
    node.bucket.hold(Some("/o/"));
    let (commit, next) = (ask(&mut ws, 4, on("COMMIT")).await, ask(&mut ws, 5, on("SELECT 1")).await);
    node.bucket.hold(None);
    println!("commit: {}, then {}", commit["error"], next["error"]);
    assert_eq!((&commit["error"]["code"], &next["error"]["code"]), (&json!("uncertain"), &json!("STREAM_CLOSED")));
    assert!(!next["error"]["message"].as_str().unwrap().contains("rolled back"));
}

/// A cursor's later steps don't say "busy" after an earlier one committed, whatever else its client asked for in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_that_committed_never_says_busy() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|c| c.stream_idle = Duration::from_secs(60)).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let db = node.a.open().await.unwrap();
    let bounds = sqlite_worker::Bounds { read_only: true, time_ms: 1000, answer_bytes: 32 << 20, truncate: false };
    let mut ws = with_stream(at).await;
    let step = |sql: &str| json!({ "stmt": { "sql": sql } });
    let steps = [step("INSERT INTO t VALUES (1)"), step("SELECT 1")];
    ask(&mut ws, 2, json!({ "type": "open_cursor", "stream_id": 1, "cursor_id": 1, "batch": { "steps": steps } })).await;
    // (The INSERT's beginning and end.)
    ask(&mut ws, 3, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 2 })).await;
    let between = ask(&mut ws, 4, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 2" } })).await;
    assert_eq!(between["error"]["code"], "CURSOR_OPEN");
    // Now there is no room for any answer of the database: its clients haven't read theirs.
    let mut held = vec![];
    for size in [100_000, 30_000] {
        while let Ok(a) = db.connect().await.unwrap().execute(sqlite_worker::Statement::new(format!("SELECT randomblob({size})"), vec![]), bounds).await {
            held.push(a);
        }
    }
    let a = ask(&mut ws, 5, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 10 })).await;
    println!("cursor: {} answers are held, then {}", held.len(), a["response"]["entries"]);
    assert_eq!(a["response"]["entries"][0]["error"]["code"], "NOT_RUN");
}

/// All statements of a request together wait for others' turns no longer than their time once more, however many they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_many_statements_that_wait_for_turns_ends_in_time() {
    const SOME: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 100000) SELECT count(*) FROM s";
    let _turn = TURN.lock().await;
    let pool = Pool::new(sqlite_worker::Config { warm: Duration::ZERO, cores: sqlite_worker::Cores::new(1), ..sqlite_worker::Config::new(Program::test()) });
    let store = common::storage::node(&common::storage::new_bucket(Duration::ZERO)).await;
    let mut dbs = vec![];
    for id in ["sqlite/a", "sqlite/b", "sqlite/c", "sqlite/d", "sqlite/e", "sqlite/f"] {
        dbs.push(Db::open_of(&pool, Who::new(id, id), common::storage::create(&store, id).await, |_| {}).unwrap());
    }
    let mine = dbs.pop().unwrap();
    let others: Vec<_> = dbs.into_iter().map(|db| tokio::spawn(async move {
        loop {
            let q = Query::parse(json!({ "sql": SOME }).to_string().as_bytes()).unwrap();
            let _ = query(&db, q, &Config::default()).await;
        }
    })).collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let many = Query::parse(json!({ "statements": vec![json!({ "sql": SOME }); 100], "transaction": true }).to_string().as_bytes()).unwrap();
    let began = Instant::now();
    let r = query(&mine, many, &Config { statement_time: Duration::from_secs(1), ..Config::default() }).await;
    let took = began.elapsed();
    others.iter().for_each(|o| o.abort());
    println!("1 s for 100 statements beside five others: {took:?}");
    assert!(r.is_err() && took < Duration::from_secs(3), "{took:?}");
}

/// Before the server stops, its WebSockets are closed: what runs is answered, and no new one is taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_stops_answers_first() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let (mut works, mut quiet, mut stranger) = (with_stream(at).await, with_stream(at).await, socket(at).await.unwrap());
    let _awake = node.a.open().await.unwrap().connect().await.unwrap();
    node.bucket.faults.lock().latency = Duration::from_secs(1);
    works.send(Message::text(json!({ "type": "request", "request_id": 2, "request": { "type": "execute", "stream_id": 1, "stmt": { "sql": "INSERT INTO t VALUES (1)" } } }).to_string())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let start = Instant::now();
    let server = node.server.get().unwrap().clone();
    let mut stops = tokio::spawn(async move { server.close_sockets().await });
    assert!(tokio::time::timeout(Duration::from_millis(300), &mut stops).await.is_err(), "it waits for what runs");
    let done = hear_one(&mut works).await;
    println!("stop: after {:?}: {done:?}", start.elapsed());
    assert!(done.to_text().unwrap().contains("response_ok"), "{done:?}");
    for ws in [&mut works, &mut quiet, &mut stranger] {
        let end = hear_one(ws).await;
        assert!(matches!(&end, Message::Close(Some(c)) if u16::from(c.code) == 1001), "{end:?}");
    }
    tokio::time::timeout(Duration::from_secs(5), stops).await.expect("every socket is gone").unwrap();
    assert!(socket(at).await.is_err());
    // (Requests over HTTP are for whoever serves them to end.)
    node.bucket.faults.lock().latency = Duration::ZERO;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "SELECT count(*) FROM t" })).await.1["results"][0]["rows"], json!([[1]]));
}

/// A WebSocket with a stream, and one request on it.
async fn with_stream(at: SocketAddr) -> Socket {
    let mut ws = socket(at).await.unwrap();
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    hear_one(&mut ws).await;
    ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await;
    ws
}

async fn ask(ws: &mut Socket, id: i32, request: J) -> J {
    ws.send(Message::text(json!({ "type": "request", "request_id": id, "request": request }).to_string())).await.unwrap();
    serde_json::from_str(hear_one(ws).await.to_text().unwrap()).unwrap()
}

/// A socket that we end answers first what was asked for on it; and a request for which there is no room fails alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_socket_never_ends_with_an_answer_pending() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let mut ws = socket(at).await.unwrap();
    let on = |id: i32, r: J| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    ws.send(on(1, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    for _ in 0..2 {
        ws.next().await.unwrap().unwrap();
    }
    // It's committed at once, and object storage takes a while to say so.
    let _awake = node.a.open().await.unwrap().connect().await.unwrap();
    node.bucket.faults.lock().latency = Duration::from_secs(1);
    ws.send(on(2, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "INSERT INTO t VALUES (1)" } }))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    // The database's other clients have most of its memory: the next message fits, its values don't.
    let (mut others, mut size) = (vec![], 32 << 20);
    while size >= 1 << 10 {
        match node.pool.memory().take(&Who::new("a", "a"), size) {
            Ok(h) => others.push(h),
            Err(_) => size /= 2,
        }
    }
    others.iter_mut().rfind(|h| h.size() >= 64 << 10).unwrap().shrink_to(0);
    let args: Vec<J> = (0..700).map(|_| json!({ "type": "null" })).collect();
    ws.send(on(3, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 1", "args": args } }))).await.unwrap();
    let busy = hear_one(&mut ws).await;
    assert!(busy.to_text().unwrap().contains(r#""request_id":3"#) && busy.to_text().unwrap().contains("busy"), "{busy:?}");
    others.clear();
    let done = hear_one(&mut ws).await;
    assert!(done.to_text().unwrap().contains(r#""request_id":2"#) && done.to_text().unwrap().contains("response_ok"), "{done:?}");
    // The same when it breaks the protocol right after.
    ws.send(on(4, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "INSERT INTO t VALUES (2)" } }))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    ws.send(Message::text("nonsense")).await.unwrap();
    let (done, end) = (hear_one(&mut ws).await, hear_one(&mut ws).await);
    println!("socket: {done:?}, then {end:?}");
    assert!(done.to_text().unwrap().contains(r#""request_id":4"#) && done.to_text().unwrap().contains("response_ok"), "{done:?}");
    assert!(matches!(&end, Message::Close(Some(c)) if u16::from(c.code) == 1002), "{end:?}");
}

async fn hear_one(ws: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(15), ws.next()).await.expect("an answer").unwrap().unwrap()
}

/// An answer has a bound, its columns' names included.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_bounded() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|_| {}).await;
    let sql = format!("SELECT 1 AS \"{}\" WHERE 0", "x".repeat(1 << 20));
    let mut requests = vec![json!({ "type": "store_sql", "sql_id": 1, "sql": sql })];
    requests.extend((0..400).map(|_| json!({ "type": "execute", "stmt": { "sql_id": 1 } })));
    requests.push(json!({ "type": "close" }));
    let body = json!({ "baton": null, "requests": requests }).to_string();
    let sent = body.len() >> 10;
    let r = reqwest::Client::new().post(format!("http://{at}/v3/pipeline")).bearer_auth("full").body(body).send().await.unwrap();
    let mut got = 0usize;
    let mut s = r.bytes_stream();
    while let Some(Ok(b)) = s.next().await {
        got += b.len();
    }
    println!("columns: a request of {sent} KB, an answer of {} MB with a bound of 32 MB", got >> 20);
    assert!(got < 64 << 20, "{} MB", got >> 20);
}

/// Rows that a client has are billed, also when the statement fails after them.
#[tokio::test(flavor = "multi_thread")]
async fn rows_that_were_sent_are_billed() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    let fill = "CREATE TABLE t(n); WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 50000) INSERT INTO t SELECT i FROM s;";
    post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [{ "type": "sequence", "sql": fill }, { "type": "close" }] })).await;
    let before = node.a.read.load(Relaxed);
    let sql = "SELECT n, abs(CASE WHEN n = 50000 THEN -9223372036854775807 - 1 ELSE n END) FROM t";
    let r = reqwest::Client::new().post(format!("http://{at}/v3/cursor")).bearer_auth("full").body(json!({ "baton": null, "batch": { "steps": [{ "stmt": { "sql": sql } }] } }).to_string()).send().await.unwrap();
    let text = r.text().await.unwrap();
    let rows = text.lines().filter(|l| l.starts_with(r#"{"type":"row""#)).count();
    let billed = node.a.read.load(Relaxed) - before;
    println!("billing: {rows} rows sent, {billed} rows read billed, the end: {}", text.lines().last().unwrap());
    let (status, _) = post(at, "/query", "full", json!({ "sql": sql.replace("SELECT n,", "SELECT max(n), sum").replace("sum abs", "sum(abs").replace(" FROM t", ") FROM t") })).await;
    println!("billing: a /query that read 50,000 rows and failed ({status}): {} rows read billed", node.a.read.load(Relaxed) - before - billed);
    assert!(billed >= rows as u64);
}

/// Who hasn't said who they are can't take the node's memory.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_fill_the_memory() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|_| {}).await;
    let mut ws = socket(at).await.unwrap();
    let mut m = String::from(r#"{"type":"request","request_id":1,"x":[[0]"#);
    m.push_str(&",[0]".repeat(7_800_000));
    m.push_str("]}");
    let size = m.len() >> 20;
    let before = mark();
    // (It's cut off long before all of this is sent.)
    let _ = ws.send(Message::text(m)).await;
    let answer = ws.next().await;
    println!("stranger: one message of {size} MB before hello: {} MB at once; then {answer:?}", peak_since(before));
    assert!(peak_since(before) < 200);
}

/// Nor its sockets for longer than hello may take.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_cannot_keep_a_socket() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| (c.strangers, c.hello_time) = (1, Duration::from_secs(2))).await;
    let mut ws = socket(at).await.unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        if ws.send(Message::Ping(vec![].into())).await.is_err() {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(100), ws.next()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let other = socket(at).await.map(|_| ()).map_err(|e| e.to_string());
    println!("pings: after {:?} without hello, another client: {other:?}", start.elapsed());
    assert!(other.is_ok());
}

/// However many of them only wait, whoever says hello is heard: the oldest of the others make room.
#[tokio::test(flavor = "multi_thread")]
async fn strangers_that_wait_keep_nobody_out() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| c.strangers = 3).await;
    let mut wait = vec![];
    for _ in 0..8 {
        wait.push(socket(at).await.unwrap());
    }
    let mut ws = socket(at).await.unwrap();
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    let said = ws.next().await.unwrap().unwrap();
    assert_eq!(said, Message::text(r#"{"type":"hello_ok"}"#));
    let first = tokio::time::timeout(Duration::from_secs(5), wait[0].next()).await.expect("the oldest is told").unwrap().unwrap();
    assert!(matches!(&first, Message::Close(Some(c)) if c.reason.contains("too many")), "{first:?}");
    assert!(tokio::time::timeout(Duration::from_millis(200), wait[7].next()).await.is_err(), "one of the last still may");
}

/// Databases of several owners: the token is the database, and its first letter the owner.
struct Many(HashMap<String, Arc<Db>>);
struct One(String, Arc<Db>);

#[async_trait::async_trait]
impl Databases for Many {
    async fn find(&self, _: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        let id = token.ok_or_else(Refused::unauthorized)?;
        let db = self.0.get(id).ok_or_else(Refused::unauthorized)?;
        Ok(Caller { database: Arc::new(One(id.into(), db.clone())), read_only: false })
    }
}

#[async_trait::async_trait]
impl Database for One {
    fn id(&self) -> &str {
        &self.0
    }
    fn owner(&self) -> &str {
        &self.0[..1]
    }
    async fn open(&self) -> Result<sqlite_worker::Awake, Refused> {
        Ok(self.1.awake()?)
    }
}

/// Owners who take all of the node's memory that they get don't take what another needs for its requests. (A very small node: 24 MB of
/// it are for what clients send, and two owners could have them all.)
#[tokio::test(flavor = "multi_thread")]
async fn many_owners_leave_room_for_another() {
    let _turn = TURN.lock().await;
    let mut worker = sqlite_worker::Config::new(Program::test());
    worker.warm = Duration::ZERO;
    worker.memory = Share { node: 64 << 20, owner: 32 << 20, database: 16 << 20 };
    let pool = Pool::new(worker);
    let store = common::storage::node(&common::storage::new_bucket(Duration::ZERO)).await;
    let db = Db::open_of(&pool, Who::new("z", "z1"), common::storage::create(&store, "sqlite/z1").await, |_| {}).unwrap();
    let router = Server::new(Arc::new(Many(HashMap::from([("z1".to_string(), db)]))), &pool, Config::default()).router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut held = vec![];
    for owner in 0..20 {
        let mut size = 16 << 20;
        while size >= 16 {
            match pool.memory().take(&Who::new(&format!("o{owner}"), &format!("o{owner}")), size) {
                Ok(h) => held.push(h),
                Err(_) => size /= 2,
            }
        }
    }
    println!("owners: 20 of them hold {} KB", pool.memory().held() >> 10);
    assert!(pool.memory().held() > 16 << 20);
    let (status, e) = post(at, "/query", "z1", json!({ "sql": "SELECT 1" })).await;
    assert_eq!(status, 200, "{e}");
    drop(half_open(at, "z1").await);
}

/// A WebSocket whose client writes its frames by hand; it has said hello.
async fn half_open(at: SocketAddr, token: &str) -> tokio::net::TcpStream {
    let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nhost: x\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-version: 13\r\nsec-websocket-protocol: hrana3\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
    // (Masked with zeros.)
    let hello = format!(r#"{{"type":"hello","jwt":"{token}"}}"#);
    let mut frame = vec![0x81, 0x80 | hello.len() as u8, 0, 0, 0, 0];
    frame.extend(hello.as_bytes());
    s.write_all(&frame).await.unwrap();
    let (mut heard, mut some) = (vec![], [0; 2000]);
    while !String::from_utf8_lossy(&heard).contains("hello_ok") {
        let n = s.read(&mut some).await.unwrap();
        assert!(n > 0, "{}", String::from_utf8_lossy(&heard));
        heard.extend(&some[..n]);
    }
    s
}

/// SQL that's stored is kept for a socket that is used. One that only listens takes next to nothing, and may stay.
#[tokio::test(flavor = "multi_thread")]
async fn stored_sql_is_not_kept_for_nobody() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|c| (c.store_idle, c.statement_time) = (Duration::from_secs(1), Duration::from_secs(3))).await;
    let mut quiet = half_open(at, "full").await;
    let mut ws = socket(at).await.unwrap();
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    let on = |id: i32, r: J| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    ws.send(on(1, json!({ "type": "store_sql", "sql_id": 1, "sql": format!("SELECT 1 -- {}", "x".repeat(1 << 20)) }))).await.unwrap();
    ws.send(on(2, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    // (A request that takes longer than that isn't silence.)
    let slow = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
    ws.send(on(3, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": slow } }))).await.unwrap();
    for _ in 0..3 {
        ws.next().await.unwrap().unwrap();
    }
    assert!(node.pool.memory().held() > 1 << 20);
    let answer = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("an answer").unwrap().unwrap();
    assert!(answer.to_text().unwrap().contains(r#""request_id":3"#), "{answer:?}");
    let end = tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("an end").unwrap().unwrap();
    assert!(matches!(&end, Message::Close(Some(c)) if c.reason.contains("connect again")), "{end:?}");
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(node.pool.memory().held() <= 4 << 10, "{}", node.pool.memory().held());
    assert!(tokio::time::timeout(Duration::from_millis(100), quiet.read(&mut [0; 10])).await.is_err(), "the quiet one is still there");
    drop(quiet);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(node.pool.memory().held(), 0);
}

/// Whatever takes a request before the server's own routes does it through `Intake::enter`: with the same places, bytes and time.
#[tokio::test(flavor = "multi_thread")]
async fn every_way_in_is_the_same() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|c| (c.requests, c.body_time) = (Share { node: 1, owner: 1, database: 1 }, Duration::from_secs(1))).await;
    let intake = node.intake.get().unwrap().clone();
    // (Another route, which reads the body and sends the request on: here to the server itself.)
    let sends_on = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let intake = intake.clone();
        async move {
            let on = |req: axum::extract::Request| async move {
                let (parts, body) = req.into_parts();
                let body = axum::body::to_bytes(body, 4 << 20).await.unwrap();
                let r = reqwest::Client::new().post(format!("http://{at}{}", parts.uri)).bearer_auth("full").body(body).send();
                // (The only place is this one's until its answer is read, so the server has none for the second.)
                let status = r.await.unwrap().status();
                (status, "answered").into_response()
            };
            intake.enter(&Who::new("a", "a"), Takes::Whole(4 << 20), req, on).await
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, sends_on).await });
    let (status, _) = post(other, "/query", "full", json!({ "sql": "SELECT 1" })).await;
    assert_eq!(status, 503, "its place is one of the same");
    // Half a body is given up, and while it was there it was counted, whether it says how long it is or not.
    for head in ["content-length: 4000000\r\n\r\n", "transfer-encoding: chunked\r\n\r\n3d0900\r\n"] {
        let mut s = tokio::net::TcpStream::connect(other).await.unwrap();
        s.write_all(format!("POST /query HTTP/1.1\r\nhost: x\r\n{head}").as_bytes()).await.unwrap();
        s.write_all(&vec![b' '; 3_000_000]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(node.pool.memory().held() >= 3_000_000, "{}", node.pool.memory().held());
        let (mut some, start) = ([0; 100], Instant::now());
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut some)).await.expect("it's given up").unwrap();
        println!("half a body: {:?} after {:?} more", String::from_utf8_lossy(&some[..n]).lines().next(), start.elapsed());
        assert!(some.starts_with(b"HTTP/1.1 408"));
        assert_eq!(node.pool.memory().held(), 0);
    }
    // One that announces too much is refused before any of it comes.
    let mut s = tokio::net::TcpStream::connect(other).await.unwrap();
    s.write_all(b"POST /query HTTP/1.1\r\nhost: x\r\ncontent-length: 5000000\r\n\r\n").await.unwrap();
    let mut some = [0; 100];
    let _ = tokio::time::timeout(Duration::from_millis(900), s.read(&mut some)).await.expect("it's refused at once").unwrap();
    assert!(some.starts_with(b"HTTP/1.1 413"));
    // An import goes on as it comes, whole, and is counted for as long as anything has it.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let memory = node.pool.memory().clone();
    let pieces = futures::stream::iter((0..50).map(|n| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![n as u8; 100_000]))));
    let req = axum::extract::Request::post("/import").body(axum::body::Body::from_stream(pieces)).unwrap();
    let run = |req: axum::extract::Request| async move {
        let all: Vec<_> = req.into_body().into_data_stream().map(Result::unwrap).collect().await;
        let _ = tx.send((memory.held(), all.concat()));
        ().into_response()
    };
    node.intake.get().unwrap().enter(&Who::new("a", "a"), Takes::Stream, req, run).await;
    let (held, all) = rx.await.unwrap();
    assert!(held >= 5_000_000 && all == (0..50).flat_map(|n| vec![n as u8; 100_000]).collect::<Vec<_>>(), "{held}");
    assert_eq!(node.pool.memory().held(), 0);
    // One that went through it already isn't counted twice on this node.
    let server = Server::new(node.clone(), &node.pool, Config { requests: Share { node: 1, owner: 1, database: 1 }, ..Default::default() });
    let req = axum::extract::Request::post("/query").header("authorization", "Bearer full").body(r#"{"sql":"SELECT 1"}"#.into()).unwrap();
    let answer = server.intake().enter(&Who::new("a", "a"), Takes::Whole(1 << 20), req, |req| async { tower::ServiceExt::oneshot(server.router(), req).await.unwrap() }).await;
    assert_eq!(answer.status(), 200);
}

/// An import whose commit has begun when its time is over is told as what becomes of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_never_says_nothing_too_early() {
    let _turn = TURN.lock().await;
    let mut worker = sqlite_worker::Config::new(Program::test());
    worker.warm = Duration::ZERO;
    let bucket = common::storage::new_bucket(Duration::ZERO);
    // (A transaction this small has layers of its own, which its commit writes first.)
    let log = tenant_log::Log::start("test", bucket.objects(), common::storage::bucket::quick()).await.unwrap();
    let store = sqlite_store::Store::start(log, sqlite_store::StoreConfig { spill_bytes: 16 << 10, ..Default::default() }).unwrap();
    let db = Db::open(&Pool::new(worker), common::storage::create(&store, "sqlite/a").await, |_| {}).unwrap();
    db.connect().await.unwrap().sequence("CREATE TABLE old(n)".into(), sqlite_worker::Bounds { read_only: false, time_ms: 5000, answer_bytes: 0, truncate: false }).await.unwrap();
    bucket.hold(Some("/o/"));
    let (sql, cfg) = ("CREATE TABLE t(b); INSERT INTO t VALUES (randomblob(400000));", Config { load_time: Duration::from_secs(1), ..Default::default() });
    let import = async {
        let start = Instant::now();
        let r = import(&db, "application/sql", sql.into(), &cfg).await;
        println!("import: with a second for it, and a commit that takes 3: {r:?} after {:?}", start.elapsed());
        r
    };
    let (r, ()) = tokio::join!(import, async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        bucket.hold(None);
    });
    assert_eq!(r.as_ref().ok(), Some(&(db.store().snapshot().unwrap().pages() as u64 * 4096)));
    let there = query(&db, Query::parse(br#"{"sql":"SELECT count(*) FROM t"}"#).unwrap(), &cfg).await.is_ok();
    assert!(there && r.is_ok(), "there: {there}, {r:?}");
}

/// An import that was kept is told as that, also if the database went to another node right after.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_is_told_from_its_commit() {
    let _turn = TURN.lock().await;
    let (node, _at) = start(|_| {}).await;
    let db = node.a.open().await.unwrap();
    db.connect().await.unwrap();
    let before = node.a.store.newest().unwrap().version();
    node.bucket.faults.lock().latency = Duration::from_millis(800);
    let cfg = Config::default();
    let (r, ()) = tokio::join!(import(&db, "application/sql", "CREATE TABLE t(n);".into(), &cfg), async {
        while node.a.store.newest().unwrap().version() == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // (It waits for object storage now.)
        tokio::time::sleep(Duration::from_millis(150)).await;
        node.a.store.close().await.unwrap();
    });
    println!("import: closed while it was being stored: {r:?}");
    assert_eq!(r.unwrap(), 2 * 4096);
}

/// SQL that ends the import's transaction by itself: never "nothing was imported". (A byte order mark is a space to SQLite.)
#[tokio::test(flavor = "multi_thread")]
async fn an_import_knows_its_own_commit() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    let sql = "\u{feff}CREATE TABLE t(n); \u{feff}COMMIT; INSERT INTO t VALUES (1); INSERT INTO nowhere VALUES (1);";
    let r = import(&node.a.open().await.unwrap(), "application/sql", sql.into(), &Default::default()).await;
    println!("import: with a hidden COMMIT: {r:?}");
    assert_eq!(r.unwrap_err().code, "sql");
    assert_eq!(post(at, "/query", "full", json!({ "sql": "SELECT count(*) FROM sqlite_schema" })).await.1["results"][0]["rows"], json!([[0]]));
}

/// A cursor that breaks off doesn't look whole.
#[tokio::test(flavor = "multi_thread")]
async fn half_an_answer_is_seen_to_be_half() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| c.read_time = Duration::from_millis(500)).await;
    let sql = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 40) SELECT zeroblob(1000000) FROM s";
    let r = reqwest::Client::new().post(format!("http://{at}/v3/cursor")).bearer_auth("full").body(json!({ "baton": null, "batch": { "steps": [{ "stmt": { "sql": sql } }] } }).to_string()).send().await.unwrap();
    let mut s = r.bytes_stream();
    s.next().await.unwrap().unwrap();
    // (Its client reads nothing for longer than it may.)
    tokio::time::sleep(Duration::from_secs(4)).await;
    let mut broke = false;
    while let Some(piece) = s.next().await {
        broke |= piece.is_err();
    }
    assert!(broke);
}

/// A database's requests that never arrive whole don't keep the others' out.
#[tokio::test(flavor = "multi_thread")]
async fn requests_that_never_end_are_ended() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| (c.requests, c.body_time) = (Share { node: 2, owner: 2, database: 2 }, Duration::from_secs(1))).await;
    let mut held = vec![];
    for _ in 0..2 {
        let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
        s.write_all(b"POST /query HTTP/1.1\r\nhost: x\r\nauthorization: Bearer full\r\ncontent-length: 1000\r\n\r\n{").await.unwrap();
        held.push(s);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (status, e) = post(at, "/query", "other", json!({ "sql": "SELECT 1" })).await;
    println!("bodies: another database's request after 2 s: {status} {e}");
    drop(held);
    assert_eq!(status, 200);
}

/// A request's parameters take about their size.
#[tokio::test]
async fn parameters_take_about_their_size() {
    let _turn = TURN.lock().await;
    for (what, item) in [("numbers", "0"), ("lists", "[0]")] {
        let n = (30 << 20) / (item.len() + 1);
        let body = format!(r#"{{"sql":"SELECT 1","params":[{}{item}]}}"#, format!("{item},").repeat(n));
        let before = mark();
        let r = Query::parse(body.as_bytes());
        println!("params: {} MB of {what} took {} MB more; ok = {}", body.len() >> 20, peak_since(before), r.is_ok());
        assert!(peak_since(before) < 200 && r.is_err());
    }
    let body = format!(r#"{{"sql":"SELECT 1","params":[{}[0]]}}"#, "[0],".repeat(7_800_000));
    let before = mark();
    let _ = Query::parse(body.as_bytes());
    assert!(peak_since(before) < 200, "{} MB", peak_since(before));
}

/// Reading SQL that arrives in small pieces costs by its size, not by its size times the pieces.
#[tokio::test(flavor = "multi_thread")]
async fn sql_in_small_pieces() {
    let _turn = TURN.lock().await;
    let (node, _at) = start(|_| {}).await;
    let import = async |pieces: usize| {
        let first = format!("CREATE TABLE IF NOT EXISTS t(n); INSERT INTO t VALUES ('{}", "x".repeat(3 << 20));
        let all = std::iter::once(first).chain((0..pieces).map(|_| "x".to_string())).chain(["');".to_string()]);
        let body = axum::body::Body::from_stream(futures::stream::iter(all.map(|s| Ok::<_, std::io::Error>(bytes::Bytes::from(s)))));
        let db = node.a.open().await.unwrap();
        let start = Instant::now();
        let r = sqlite_server::import(&db, "application/sql", body, &Default::default()).await;
        assert!(r.is_ok(), "{r:?}");
        start.elapsed()
    };
    // (The best of three each, in turns: another program may take the processor for a moment.)
    let (mut few, mut many) = (Duration::MAX, Duration::MAX);
    for _ in 0..3 {
        few = few.min(import(100).await);
        many = many.min(import(1000).await);
    }
    println!("import: 3 MB and then 100 pieces of a byte: {few:?}, and 1,000: {many:?}");
    assert!(many < 4 * few, "{many:?} against {few:?}");
}

/// The write lock is given back when its time is over, also within one request.
#[tokio::test(flavor = "multi_thread")]
async fn the_write_lock_has_a_time() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| {
        c.writer_time = Duration::from_secs(1);
        c.writer_idle = Duration::from_secs(1);
    })
    .await;
    post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await;
    let mut requests = vec![execute("BEGIN IMMEDIATE")];
    requests.extend((0..1500).map(|_| execute("SELECT length(randomblob(4000000))")));
    requests.push(execute("COMMIT"));
    let start = Instant::now();
    let long = tokio::spawn(async move { post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": requests })).await });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut tries = 0;
    let got = loop {
        tries += 1;
        if post(at, "/query", "full", json!({ "sql": "INSERT INTO t VALUES (1)" })).await.0 == 200 {
            break start.elapsed();
        }
    };
    let (_, a) = long.await.unwrap();
    println!("lock: another write got its turn after {got:?} and {tries} tries, with a bound of 1 s; the last COMMIT: {}", a["results"][1501]["type"]);
    assert!(got < Duration::from_secs(10), "{got:?}");
}

/// A client that reads slowly costs only itself, whether it reads on in the end or leaves.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_reader_costs_only_itself() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| c.statement_time = Duration::from_secs(1)).await;
    post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await;
    // (Rows so large that a few fill every buffer on the way: the statement does wait for its reader.)
    let sql = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT zeroblob(3000000) FROM s";
    for leaves in [false, true] {
        let slow = reqwest::Client::new().post(format!("http://{at}/v3/cursor")).bearer_auth("reader").body(json!({ "baton": null, "batch": { "steps": [{ "stmt": { "sql": sql } }] } }).to_string()).send().await.unwrap();
        let mut slow = slow.bytes_stream();
        slow.next().await.unwrap().unwrap();
        let (_, a) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [execute("BEGIN"), execute("SELECT * FROM t")] })).await;
        // (Longer than its statement may run and its worker may take to stop.)
        tokio::time::sleep(Duration::from_millis(4500)).await;
        if leaves {
            drop(slow);
            tokio::time::sleep(Duration::from_millis(500)).await;
        } else {
            while let Some(Ok(_)) = slow.next().await {}
        }
        let (status, e) = post(at, "/v3/pipeline", "full", json!({ "baton": a["baton"], "requests": [execute("INSERT INTO t VALUES (1)"), execute("COMMIT"), { "type": "close" }] })).await;
        assert_eq!((status, &e["results"][0]["type"], &e["results"][1]["type"]), (200, &json!("ok"), &json!("ok")), "leaves: {leaves}: {e}");
    }
}

/// A message that stops halfway doesn't keep what it holds. A socket that says nothing at all may stay.
#[tokio::test(flavor = "multi_thread")]
async fn half_a_message_is_given_up() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| c.body_time = Duration::from_secs(1)).await;
    let mut quiet = socket(at).await.unwrap();
    let hello = r#"{"type":"hello","jwt":"full"}"#;
    quiet.send(Message::text(hello)).await.unwrap();
    quiet.send(Message::Ping(vec![1; 100].into())).await.unwrap();
    let mut half = tokio::net::TcpStream::connect(at).await.unwrap();
    half.write_all(b"GET / HTTP/1.1\r\nhost: x\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-version: 13\r\nsec-websocket-protocol: hrana3\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
    // (Frames masked with zeros: hello, and a text of 1 MB of which half comes.)
    let mut frames = vec![0x81, 0x80 | hello.len() as u8, 0, 0, 0, 0];
    frames.extend(hello.as_bytes());
    frames.extend([0x81, 0x80 | 127]);
    frames.extend((1u64 << 20).to_be_bytes());
    frames.extend([0; 4]);
    frames.extend(vec![b' '; 1 << 19]);
    half.write_all(&frames).await.unwrap();
    let mut all = vec![];
    tokio::time::timeout(Duration::from_secs(5), half.read_to_end(&mut all)).await.expect("the socket is closed").unwrap();
    assert!(String::from_utf8_lossy(&all).contains("took too long"), "{}", String::from_utf8_lossy(&all));
    // The other one has been silent for longer than that by now.
    quiet.send(Message::text(json!({ "type": "request", "request_id": 1, "request": { "type": "open_stream", "stream_id": 1 } }).to_string())).await.unwrap();
    let mut heard = vec![];
    while heard.len() < 3 {
        heard.push(tokio::time::timeout(Duration::from_secs(5), quiet.next()).await.unwrap().unwrap().unwrap());
    }
    assert!(heard.iter().any(|m| m.to_text().is_ok_and(|t| t.contains("response_ok"))), "{heard:?}");
}

/// One database's streams don't take the places of the others' transactions.
#[tokio::test(flavor = "multi_thread")]
async fn streams_that_wait_are_shared_out() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| (c.stream_idle, c.streams) = (Duration::from_secs(120), Share { node: 300, owner: 200, database: 200 })).await;
    let client = reqwest::Client::new();
    let body = json!({ "baton": null, "requests": [{ "type": "store_sql", "sql_id": 1, "sql": "x" }] }).to_string();
    let start = Instant::now();
    futures::stream::iter(0..400)
        .for_each_concurrent(64, |_| async {
            let _ = client.post(format!("http://{at}/v3/pipeline")).bearer_auth("full").body(body.clone()).send().await.unwrap().bytes().await;
        })
        .await;
    println!("streams: 400 small requests took {:?}", start.elapsed());
    let (status, a) = post(at, "/v3/pipeline", "other", json!({ "baton": null, "requests": [execute("BEGIN IMMEDIATE")] })).await;
    println!("streams: another database's BEGIN: {status}, {}, baton {}", a["results"][0]["type"], a["baton"]);
    assert!(a["baton"].is_string());
}

/// What a socket's requests take while they wait is bounded.
#[tokio::test(flavor = "multi_thread")]
async fn a_sockets_queue_is_bounded() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|_| {}).await;
    let mut ws = socket(at).await.unwrap();
    let on = |id: i32, r: J| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    ws.send(Message::text(json!({ "type": "hello", "jwt": "full" }).to_string())).await.unwrap();
    ws.send(on(1, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    let forever = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
    ws.send(on(2, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": forever } }))).await.unwrap();
    let before = mark();
    let big = "x".repeat(16 << 20);
    let sent = AtomicUsize::new(0);
    let all = async {
        for id in 3..63 {
            ws.send(on(id, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT ?", "args": [{ "type": "text", "value": big }] } }))).await.unwrap();
            sent.fetch_add(1, Relaxed);
        }
    };
    // (Nothing is read any more while so much waits.)
    assert!(tokio::time::timeout(Duration::from_secs(5), all).await.is_err(), "{} were taken", sent.load(Relaxed));
    let held = NOW.load(Relaxed).saturating_sub(before) >> 20;
    println!("queue: one stream of one socket holds {held} MB that wait");
    assert!(held < 128, "{held} MB");
}

/// An integer that has no 64 bits is refused on both ends.
#[tokio::test]
async fn an_integer_is_never_rounded() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|_| {}).await;
    for n in ["9223372036854775808", "-9223372036854775809", "18446744073709551616"] {
        let r = reqwest::Client::new().post(format!("http://{at}/query")).bearer_auth("full").body(format!(r#"{{"sql":"SELECT ?, typeof(?1)","params":[{n}]}}"#)).send().await.unwrap();
        assert_eq!(r.status(), 400, "{n}");
    }
}

/// A dump that nobody reads gives its place back.
#[tokio::test(flavor = "multi_thread")]
async fn a_dump_nobody_reads_ends() {
    let _turn = TURN.lock().await;
    let (_node, at) = start(|c| (c.requests, c.read_time) = (Share { node: 1, owner: 1, database: 1 }, Duration::from_secs(1))).await;
    let fill = "CREATE TABLE t(b); WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 20000) INSERT INTO t SELECT randomblob(1000) FROM s;";
    post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [{ "type": "sequence", "sql": fill }, { "type": "close" }] })).await;
    let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
    s.write_all(b"GET /dump HTTP/1.1\r\nhost: x\r\nauthorization: Bearer reader\r\n\r\n").await.unwrap();
    let mut some = [0; 1000];
    s.read_exact(&mut some).await.unwrap();
    let start = Instant::now();
    loop {
        let (status, e) = post(at, "/query", "other", json!({ "sql": "SELECT 1" })).await;
        if status == 200 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{status} {e}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("dump: another database's request had its place after {:?}", start.elapsed());
}

/// SQL that is stored once and named often is held once, and counted as long as it's stored.
#[tokio::test(flavor = "multi_thread")]
async fn stored_sql_is_held_once() {
    let _turn = TURN.lock().await;
    let (node, at) = start(|_| {}).await;
    let sql = format!("SELECT 1 /*{}*/", "x".repeat(3 << 20));
    let step = json!({ "stmt": { "sql_id": 1 }, "condition": { "type": "error", "step": 0 } });
    let requests = json!([{ "type": "store_sql", "sql_id": 1, "sql": sql }, { "type": "batch", "batch": { "steps": vec![step; 2000] } }]);
    let before = mark();
    let (status, a) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": requests })).await;
    println!("stored: 2,000 steps of 3 MB of SQL took {} MB at once", peak_since(before));
    assert!(status == 200 && a["results"][1]["type"] == "ok" && peak_since(before) < 200);
    assert!(node.pool.memory().held() > 3 << 20);
    post(at, "/v3/pipeline", "full", json!({ "baton": a["baton"], "requests": [{ "type": "close" }] })).await;
    assert_eq!(node.pool.memory().held(), 0);
}
