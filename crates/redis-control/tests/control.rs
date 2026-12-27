//! The Redis control plane end to end: API → node → clients.

use redis_control::{Control, RedisConfig};
use redis_engine::Reply;
use redis_server::client::RespClient;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

struct Env {
    control: Arc<Control>,
    api: String,
    resp: std::net::SocketAddr,
    http: reqwest::Client,
}

async fn env() -> Env {
    env_with(|_| {}).await
}

async fn env_with(set: impl FnOnce(&mut RedisConfig)) -> Env {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let i = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("roll-redis-control-{}-{n}-{i}", std::process::id()));
    let objects = redis_server::persist::test_objects("control");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let resp = listener.local_addr().unwrap();
    let mut cfg = RedisConfig::local(home);
    cfg.resp_port = resp.port();
    cfg.flush_interval = Duration::from_millis(20);
    set(&mut cfg);
    let control = Control::new(cfg, objects).await.unwrap();
    let dir: Arc<dyn redis_server::Directory> = control.node.clone();
    tokio::spawn(redis_server::serve_tcp(listener, dir));
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", api_listener.local_addr().unwrap());
    let router = redis_control::api::router(control.clone());
    tokio::spawn(async move { axum::serve(api_listener, router).await });
    Env { control, api, resp, http: reqwest::Client::new() }
}

impl Env {
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.api));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (s, v) = self.call(reqwest::Method::POST, path, Some(body)).await;
        assert_eq!(s, 200, "{path}: {v}");
        v
    }

    async fn connect(&self, token: &str) -> RespClient {
        let mut c = RespClient::connect(self.resp).await.unwrap();
        assert_eq!(c.cmd(["AUTH", token]).await.unwrap(), Reply::Ok);
        c
    }
}

fn token(v: &Value) -> String {
    v["rest_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn lifecycle() {
    let e = env().await;
    let db = e.post("/v1/redis/databases", json!({"name": "cache", "max_memory_mb": 64})).await;
    let id = db["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("rdb_"));
    assert_eq!(db["status"]["state"], "idle");
    assert!(db["redis_url"].as_str().unwrap().starts_with("redis://default:rdb_"));
    let (s, v) = e.call(reqwest::Method::POST, "/v1/redis/databases", Some(json!({"name": "cache"}))).await;
    assert_eq!((s, v["error"].as_str().unwrap()), (409, "a database named cache already exists"));
    let (s, _) = e.call(reqwest::Method::POST, "/v1/redis/databases", Some(json!({"name": "x", "eviction_policy": "nope"}))).await;
    assert_eq!(s, 400);

    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    // The plan's memory is enforced and can't be raised by the tenant.
    assert_eq!(c.cmd(["CONFIG", "GET", "maxmemory"]).await.unwrap(), Reply::Array(vec![Reply::bulk(b"maxmemory"), Reply::bulk(b"67108864")]));
    assert!(c.cmd(["CONFIG", "SET", "maxmemory", "0"]).await.unwrap().is_error());
    assert_eq!(c.cmd(["CONFIG", "SET", "maxmemory", "32mb"]).await.unwrap(), Reply::Ok);

    // Settings apply live.
    let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/redis/databases/{id}"), Some(json!({"eviction_policy": "allkeys-lru", "max_memory_mb": 128}))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(c.cmd(["CONFIG", "GET", "maxmemory-policy"]).await.unwrap(), Reply::Array(vec![Reply::bulk(b"maxmemory-policy"), Reply::bulk(b"allkeys-lru")]));
    let (_, shown) = e.call(reqwest::Method::GET, "/v1/redis/databases/cache", None).await;
    assert_eq!(shown["status"]["state"], "active");
    assert_eq!(shown["status"]["keys"], 1);

    // The console endpoint.
    let r = e.post(&format!("/v1/redis/databases/{id}/command"), json!({"command": ["INCRBY", "n", 5]})).await;
    assert_eq!(r, json!({"result": 5}));

    // Password rotation: new connections need the new token.
    let rotated = e.post(&format!("/v1/redis/databases/{id}/password"), json!({})).await;
    let mut old = RespClient::connect(e.resp).await.unwrap();
    assert!(old.cmd(["AUTH", &token(&db)]).await.unwrap().is_error());
    e.connect(&token(&rotated)).await;
    assert_eq!(c.cmd(["PING"]).await.unwrap(), Reply::status("PONG"));

    // Usage is metered while loaded.
    e.control.sample(&mut Default::default()).unwrap();
    let (_, u) = e.call(reqwest::Method::GET, &format!("/v1/redis/databases/{id}/usage?days=1"), None).await;
    assert_eq!(u["active_seconds"], 60);
    assert!(u["commands"].as_i64().unwrap() >= 5);
    assert!(u["cost"]["total_usd"].as_f64().unwrap() > 0.0);
    assert!(u["cost"]["elasticache_serverless_usd"].as_f64().unwrap() > u["cost"]["total_usd"].as_f64().unwrap());

    let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/redis/databases/{id}"), None).await;
    assert_eq!(s, 200);
    assert!(c.cmd(["PING"]).await.is_err(), "clients of a deleted database are disconnected");
    let (s, _) = e.call(reqwest::Method::GET, &format!("/v1/redis/databases/{id}"), None).await;
    assert_eq!(s, 404);
}

/// The window that's offered is one that can be gone back through: the log before the first
/// snapshot is kept, and where an older server dropped it, the API says where it starts.
#[tokio::test]
async fn no_moment_is_offered_that_cant_be_reached() {
    use redis_server::persist;
    let e = env().await;
    let db = e.post("/v1/redis/databases", json!({"name": "app"})).await;
    let (id, created) = (db["id"].as_str().unwrap().to_string(), db["created_at"].as_i64().unwrap());
    let path = format!("/v1/redis/databases/{id}");
    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["SET", "v", "1"]).await.unwrap(), Reply::Ok);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let t1 = redis_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.cmd(["SET", "v", "2"]).await.unwrap(), Reply::Ok);
    let loaded = e.control.node.get_loaded(&id).unwrap();
    let snap = e.control.node.shipper.as_ref().unwrap().snapshot(&loaded, 7 * 86_400_000).await.unwrap().unwrap();
    let (_, d) = e.call(reqwest::Method::GET, &path, None).await;
    assert_eq!(d["restorable_from"], created);
    e.post(&format!("{path}/restore"), json!({"at": t1})).await;
    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["GET", "v"]).await.unwrap(), Reply::bulk(b"1"));

    // As an older server leaves it: the first snapshot, and nothing from before it.
    drop((c, loaded));
    e.post(&format!("{path}/unload"), json!({})).await;
    let m = persist::read_manifest(e.control.objects(), &id).await.unwrap().unwrap();
    let old = persist::Manifest { snapshots: vec![snap.clone()], end: snap.offset, version: m.version, ..Default::default() };
    assert!(persist::replace_manifest(e.control.objects(), &id, &old).await.unwrap());
    let (_, d) = e.call(reqwest::Method::GET, &path, None).await;
    let from = d["restorable_from"].as_i64().unwrap();
    assert!(from > t1 && from * 1000 >= snap.at_ms, "{from}");
    for (what, body) in [("restore", json!({"at": t1})), ("branches", json!({"name": "early", "at": t1}))] {
        let (s, v) = e.call(reqwest::Method::POST, &format!("{path}/{what}"), Some(body)).await;
        assert_eq!(s, 400, "{v}");
        assert!(v.to_string().contains(&from.to_string()), "{v}");
    }
}

/// The part of a restore's answer after `<id>.`.
fn archive_of<'a>(res: &'a Value, id: &str) -> &'a str {
    res["previous_state"].as_str().unwrap().strip_prefix(id).unwrap().strip_prefix('.').unwrap()
}

#[tokio::test]
async fn branches_restore_and_replicas() {
    let e = env().await;
    let db = e.post("/v1/redis/databases", json!({"name": "app"})).await;
    let id = db["id"].as_str().unwrap().to_string();
    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["SET", "v", "1"]).await.unwrap(), Reply::Ok);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let t1 = redis_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.cmd(["SET", "v", "2"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "w", "x"]).await.unwrap(), Reply::Ok);

    // A branch at t1 sees v=1 and no w.
    let br = e.post(&format!("/v1/redis/databases/{id}/branches"), json!({"name": "app-t1", "at": t1})).await;
    assert_eq!(br["parent_id"], id.as_str());
    let mut b = e.connect(&token(&br)).await;
    assert_eq!(b.cmd(["GET", "v"]).await.unwrap(), Reply::bulk(b"1"));
    assert_eq!(b.cmd(["EXISTS", "w"]).await.unwrap(), Reply::Int(0));
    assert_eq!(b.cmd(["SET", "v", "branch"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["GET", "v"]).await.unwrap(), Reply::bulk(b"2"));

    // A read replica follows the primary.
    let rep = e.post(&format!("/v1/redis/databases/{id}/replicas"), json!({})).await;
    assert!(rep["id"].as_str().unwrap().starts_with("rre_"));
    let mut r = e.connect(&token(&rep)).await;
    assert_eq!(r.cmd(["GET", "w"]).await.unwrap(), Reply::bulk(b"x"));
    assert_eq!(c.cmd(["SET", "z", "new"]).await.unwrap(), Reply::Ok);
    let mut seen = false;
    for _ in 0..200 {
        if r.cmd(["GET", "z"]).await.unwrap() == Reply::bulk(b"new") {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(seen, "replica catches up");
    let (_, shown) = e.call(reqwest::Method::GET, &format!("/v1/redis/databases/{id}"), None).await;
    let st = &shown["replicas"][0]["status"];
    assert_eq!(st["state"], "active");
    assert!(st["offset"].as_u64().unwrap() > 0);
    assert!(st["lag_bytes"].is_u64(), "{st}");
    let (_, listed) = e.call(reqwest::Method::GET, &format!("/v1/redis/databases/{id}/replicas"), None).await;
    assert_eq!(listed[0]["status"]["state"], "active");
    assert!(r.cmd(["SET", "a", "b"]).await.unwrap().is_error());

    // Restore in place to t1: clients are disconnected and come back to the old state.
    let res = e.post(&format!("/v1/redis/databases/{id}/restore"), json!({"at": t1})).await;
    assert!(res["previous_state"].as_str().unwrap().starts_with(&id));
    assert!(c.cmd(["PING"]).await.is_err());
    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["GET", "v"]).await.unwrap(), Reply::bulk(b"1"));
    assert_eq!(c.cmd(["EXISTS", "w", "z"]).await.unwrap(), Reply::Int(0));
    // …and keeps working (and durable) after the restore.
    assert_eq!(c.cmd(["SET", "after", "restore"]).await.unwrap(), Reply::Ok);
    drop(c);
    assert!(e.post(&format!("/v1/redis/databases/{id}/unload"), json!({})).await["unloaded"].as_bool().unwrap());
    let mut c = e.connect(&token(&db)).await;
    assert_eq!(c.cmd(["MGET", "v", "after"]).await.unwrap(), Reply::Array(vec![Reply::bulk(b"1"), Reply::bulk(b"restore")]));

    // Out of the window.
    let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/redis/databases/{id}/restore"), Some(json!({"at": 1}))).await;
    assert_eq!(s, 400);
    // Another restore's archive name.
    let taken = archive_of(&res, &id);
    let (s, v) = e.call(reqwest::Method::POST, &format!("/v1/redis/databases/{id}/restore"), Some(json!({"at": t1 + 1, "archive": taken}))).await;
    assert_eq!((s, v["error"].as_str().unwrap().contains("choose another archive name")), (409, true));

    // The archived pre-restore state lasts as long as the restore window.
    let archive = res["previous_state"].as_str().unwrap();
    assert_eq!(e.control.expire_archives().await.unwrap(), 0);
    let (s, _) = e.call(reqwest::Method::PATCH, &format!("/v1/redis/databases/{id}"), Some(json!({"history_retention_s": 0}))).await;
    assert_eq!(s, 200);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(e.control.expire_archives().await.unwrap(), 1);
    assert!(redis_server::persist::read_manifest(e.control.objects(), archive).await.unwrap().is_none());

    // Branches carry their own history: the parent can go, and the branch still loads.
    drop((b, c, r));
    let (s, v) = e.call(reqwest::Method::DELETE, &format!("/v1/redis/databases/{id}"), None).await;
    assert_eq!(s, 200, "{v}");
    assert!(redis_server::persist::read_manifest(e.control.objects(), &id).await.unwrap().is_none());
    let bid = br["id"].as_str().unwrap();
    assert!(e.post(&format!("/v1/redis/databases/{bid}/unload"), json!({})).await["unloaded"].as_bool().unwrap());
    let mut b = e.connect(&token(&br)).await;
    assert_eq!(b.cmd(["GET", "v"]).await.unwrap(), Reply::bulk(b"branch"));
}

/// A node told to let commands reach public addresses only says so to every database it loads,
/// whichever way the command comes; one that isn't connects.
#[tokio::test]
async fn commands_reach_public_addresses_only() {
    for (public_only, answer) in [(true, "IOERR error or timeout connecting to the client: its host has to be a public address"), (false, "IOERR error or timeout writing to target instance")] {
        let e = env_with(|c| c.public_only = public_only).await;
        let db = e.post("/v1/redis/databases", json!({"name": "moving"})).await;
        let mut c = e.connect(&token(&db)).await;
        assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
        // Nothing listens on port 1.
        let args = ["MIGRATE", "127.0.0.1", "1", "k", "0", "300"];
        assert_eq!(c.cmd(args).await.unwrap(), Reply::Error(answer.into()));
        let (_, v) = e.call(reqwest::Method::POST, &format!("/v1/redis/databases/{}/command", db["id"].as_str().unwrap()), Some(json!({ "command": args }))).await;
        assert_eq!(v["error"], answer, "{v}");
    }
}

/// Polls `f` until it has waited more than `n` times, then drops it, as the request of a client
/// that hung up is. Its answer, if it ended before that.
async fn cut_off<F: Future>(f: F, n: usize) -> Option<F::Output> {
    let mut f = std::pin::pin!(f);
    let mut left = n;
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        std::task::Poll::Ready(r) => std::task::Poll::Ready(Some(r)),
        std::task::Poll::Pending if left == 0 => std::task::Poll::Ready(None),
        std::task::Poll::Pending => {
            left -= 1;
            std::task::Poll::Pending
        }
    })
    .await
}

/// The manifests in storage of databases that aren't there: each keeps data nobody can reach.
async fn unowned(c: &Control) -> Vec<String> {
    let mut left = Vec::new();
    for (key, _) in c.objects().list("redis/db/").await.unwrap() {
        let id = key["redis/db/".len()..].split(['/', '.']).next().unwrap();
        if key.ends_with("/manifest.json") && c.get(id).is_err() {
            left.push(key);
        }
    }
    left
}

/// A delete whose client hangs up, wherever it was: the database is gone, or serves with all it had
/// and can be deleted again, and the server's other database keeps everything. What's gone leaves
/// nothing in storage.
#[tokio::test]
async fn a_delete_cut_off_anywhere_loses_nothing() {
    use redis_server::persist::{Until, restore_at};
    let mut wrong = Vec::new();
    for n in 0.. {
        // Only the test and the delete itself store anything.
        let e = env_with(|c| c.flush_interval = Duration::from_secs(3600)).await;
        let a = e.post("/v1/redis/databases", json!({"name": "a"})).await;
        let b = e.post("/v1/redis/databases", json!({"name": "b"})).await;
        let (a_id, b_id) = (a["id"].as_str().unwrap(), b["id"].as_str().unwrap());
        let (mut ca, mut cb) = (e.connect(&token(&a)).await, e.connect(&token(&b)).await);
        for c in [&mut ca, &mut cb] {
            assert_eq!(c.cmd(["SET", "before", "1"]).await.unwrap(), Reply::Ok);
        }
        let ended = cut_off(e.control.delete(a_id), n).await;
        // What was on its way to storage arrives.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(cb.cmd(["SET", "after", "1"]).await.unwrap(), Reply::Ok);
        e.control.shipper.flush().await.unwrap();
        // What the next server would load.
        let back = redis_server::Database::new(b_id, Default::default(), 1);
        match restore_at(e.control.objects(), b_id, &back, Until::LATEST, e.control.shipper.codec().as_deref()).await {
            Err(why) => wrong.push(format!("cut at wait {n}: the other database can't be loaded: {why}")),
            Ok(_) => {
                let got = back.engine(0).call(&mut redis_engine::Client::new(1), &["EXISTS".into(), "before".into(), "after".into()]).unwrap_reply();
                if got != Reply::Int(2) {
                    wrong.push(format!("cut at wait {n}: the other database has {got:?} of its 2 keys"));
                }
            }
        }
        if e.control.get(a_id).is_ok() {
            let read = async { e.connect(&token(&a)).await.cmd(["GET", "before"]).await.unwrap() };
            match tokio::time::timeout(Duration::from_secs(3), read).await {
                Ok(v) if v == Reply::bulk(b"1") => {}
                got => wrong.push(format!("cut at wait {n}: a client of the database gets {got:?}")),
            }
            match tokio::time::timeout(Duration::from_secs(10), e.control.delete(a_id)).await {
                Ok(Ok(())) => {}
                got => wrong.push(format!("cut at wait {n}: it can't be deleted any more: {got:?}")),
            }
        }
        e.control.clear_gone().await.unwrap();
        let left = unowned(&e.control).await;
        if !left.is_empty() {
            wrong.push(format!("cut at wait {n}: left in storage: {left:?}"));
        }
        if let Some(r) = ended {
            r.unwrap();
            assert!(e.control.get(a_id).is_err());
            break;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A branch whose client hangs up, wherever it was, is there with its parent's data or leaves
/// nothing in storage; nor does one whose name another took meanwhile.
#[tokio::test]
async fn a_branch_that_never_came_to_be_leaves_nothing() {
    for n in 0.. {
        let e = env().await;
        let a = e.post("/v1/redis/databases", json!({"name": "a"})).await;
        assert_eq!(e.connect(&token(&a)).await.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
        let a_id = a["id"].as_str().unwrap();
        let ended = cut_off(e.control.branch(a_id, "copy", None), n).await;
        // What was on its way to storage arrives.
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Later than a branch may take.
        e.control.store.sql().execute("UPDATE redis_unlisted SET at = 0", ()).unwrap();
        e.control.clear_gone().await.unwrap();
        assert_eq!(unowned(&e.control).await, Vec::<String>::new(), "cut at wait {n}");
        let there = e.control.get("copy").is_ok();
        for name in ["a", "copy"].into_iter().take(1 + there as usize) {
            let r = e.post(&format!("/v1/redis/databases/{name}/command"), json!({"command": ["GET", "k"]})).await;
            assert_eq!(r, json!({"result": "v"}), "cut at wait {n}: {name}");
        }
        if let Some(r) = ended {
            r.unwrap();
            assert!(there);
            let (one, other) = tokio::join!(e.control.branch(a_id, "same", None), e.control.branch(a_id, "same", None));
            assert!(one.is_ok() != other.is_ok(), "{one:?} {other:?}");
            assert_eq!(unowned(&e.control).await, Vec::<String>::new());
            break;
        }
    }
}

/// A server that stops right after it took a database off the list: the next one takes its data
/// from storage, and leaves what a branch of it still needs.
#[tokio::test]
async fn a_delete_goes_on_after_a_restart() {
    use redis_server::persist::{Until, collect_garbage, restore_at};
    let e = env().await;
    let a = e.post("/v1/redis/databases", json!({"name": "a"})).await;
    let a_id = a["id"].as_str().unwrap();
    assert_eq!(e.connect(&token(&a)).await.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    let copy = e.control.branch(a_id, "copy", None).await.unwrap();
    e.control.node.evict(a_id).await.unwrap();
    let (cfg, objects) = (e.control.cfg.clone(), e.control.objects().clone());
    e.control.store.delete_db(a_id, 1).unwrap();
    assert_eq!(unowned(&e.control).await.len(), 1);

    let next = Control::new(cfg, objects.clone()).await.unwrap();
    let cleared = async {
        while !unowned(&next).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), cleared).await.expect("what it had in storage goes");
    // Nothing was left when it looked again: the work is done.
    next.clear_gone().await.unwrap();
    assert_eq!(next.store.going(2).unwrap(), []);
    for _ in 0..2 {
        collect_garbage(&objects, Duration::ZERO, |_| None).await.unwrap();
    }
    let back = redis_server::Database::new(&copy.id, Default::default(), 1);
    restore_at(&objects, &copy.id, &back, Until::LATEST, next.shipper.codec().as_deref()).await.unwrap();
    assert_eq!(back.engine(0).call(&mut redis_engine::Client::new(1), &["GET".into(), "k".into()]).unwrap_reply(), Reply::bulk(b"v"));
}
