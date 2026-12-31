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

/// A replica that nobody unloads after its primary was restored finds that out by itself: it has the
/// earlier state then, and what's written from there on.
#[tokio::test]
async fn a_replica_follows_its_primary_through_a_restore() {
    let library = |name: &str| format!("#!lua name={name}\nredis.register_function('{name}', function() return 1 end)");
    let e = env().await;
    let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
    let id = db["id"].as_str().unwrap().to_string();
    let mut c = e.connect(&token(&db)).await;
    assert!(!c.cmd(["FUNCTION", "LOAD", &library("kept")]).await.unwrap().is_error());
    assert_eq!(c.cmd(["SELECT", "3"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "v", "before"]).await.unwrap(), Reply::Ok);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let at = redis_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.cmd(["SET", "undone", "1"]).await.unwrap(), Reply::Ok);
    assert!(!c.cmd(["FUNCTION", "LOAD", &library("undone")]).await.unwrap().is_error());
    assert_eq!(c.cmd(["FUNCTION", "DELETE", "kept"]).await.unwrap(), Reply::Ok);
    let rep = e.post(&format!("/v1/redis/databases/{id}/replicas"), json!({})).await;
    let mut r = e.connect(&token(&rep)).await;
    assert_eq!(databases(&mut r).await.into_keys().collect::<Vec<_>>(), ["3:undone", "3:v"]);
    assert!(r.cmd(["FCALL_RO", "kept", "0"]).await.unwrap().is_error());

    e.control.node.restore_in_place(&id, redis_server::persist::Until::time(at * 1000), None, 3_600_000).await.unwrap();
    let mut c = e.connect(&token(&db)).await;
    let (primary, replica) = both(&mut c, &mut r).await;
    assert_eq!((&replica, replica.len()), (&primary, 1));
    // The log goes on in one database, without naming it each time.
    assert_eq!(c.cmd(["SELECT", "4"]).await.unwrap(), Reply::Ok);
    for k in ["new", "newer"] {
        assert_eq!(c.cmd(["SET", k, "1"]).await.unwrap(), Reply::Ok);
        let (primary, replica) = both(&mut c, &mut r).await;
        assert_eq!(replica, primary);
        assert_eq!(c.cmd(["SELECT", "4"]).await.unwrap(), Reply::Ok);
    }
    let libraries = [c.cmd(["FUNCTION", "LIST", "WITHCODE"]).await.unwrap(), r.cmd(["FUNCTION", "LIST", "WITHCODE"]).await.unwrap()];
    assert_eq!(libraries[0], libraries[1]);
    assert!(format!("{libraries:?}").contains("name=kept") && !format!("{libraries:?}").contains("name=undone"));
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

/// Every key of every logical database, with its value, as this connection sees them.
async fn databases(c: &mut RespClient) -> std::collections::BTreeMap<String, String> {
    let mut all = std::collections::BTreeMap::new();
    for db in 0..16 {
        assert_eq!(c.cmd(["SELECT", &db.to_string()]).await.unwrap(), Reply::Ok);
        let Reply::Array(keys) = c.cmd(["KEYS", "*"]).await.unwrap() else { panic!("no keys") };
        for k in keys {
            let Reply::Bulk(k) = k else { panic!("no key") };
            let k = String::from_utf8(k.to_vec()).unwrap();
            let v = c.cmd(["GET", &k]).await.unwrap();
            all.insert(format!("{db}:{k}"), format!("{v:?}"));
        }
    }
    all
}

/// What a replica has once it stopped changing, beside its primary's.
async fn both(p: &mut RespClient, r: &mut RespClient) -> (Vec<String>, Vec<String>) {
    let want = databases(p).await;
    let mut got = databases(r).await;
    for _ in 0..60 {
        if got == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        got = databases(r).await;
    }
    (want.iter().map(|(k, v)| format!("{k}={v}")).collect(), got.iter().map(|(k, v)| format!("{k}={v}")).collect())
}

/// The log names a logical database only when that changes. A replica that's opened, or starts over, in
/// the middle of it goes on in the database the log is in: each has what its primary's has, whoever
/// wrote there next, a client, a transaction, a script or two clients in turns.
#[tokio::test]
async fn a_replica_has_its_primarys_logical_databases() {
    for next in ["a write", "a transaction", "a script", "clients in turns"] {
        let e = env().await;
        let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
        let id = db["id"].as_str().unwrap().to_string();
        let mut c = e.connect(&token(&db)).await;
        assert_eq!(c.cmd(["SELECT", "3"]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["SET", "before", "1"]).await.unwrap(), Reply::Ok);
        let rep = e.post(&format!("/v1/redis/databases/{id}/replicas"), json!({})).await;
        let mut r = e.connect(&token(&rep)).await;
        assert_eq!(databases(&mut r).await.into_keys().collect::<Vec<_>>(), ["3:before"], "{next}");
        let mut other = e.connect(&token(&db)).await;
        assert_eq!(other.cmd(["SELECT", "2"]).await.unwrap(), Reply::Ok);
        match next {
            "a write" => assert_eq!(c.cmd(["SET", "after", "1"]).await.unwrap(), Reply::Ok),
            "a transaction" => {
                for cmd in [vec!["MULTI"], vec!["SET", "a", "1"], vec!["SELECT", "5"], vec!["SET", "b", "1"], vec!["EXEC"], vec!["SET", "c", "1"]] {
                    assert!(!c.cmd(cmd).await.unwrap().is_error());
                }
            }
            "a script" => {
                let script = "redis.call('set','a','1') redis.call('select',7) redis.call('set','b','1') return 1";
                assert_eq!(c.cmd(["EVAL", script, "0"]).await.unwrap(), Reply::Int(1));
                assert_eq!(c.cmd(["SET", "c", "1"]).await.unwrap(), Reply::Ok);
            }
            _ => {
                for i in 0..3 {
                    assert_eq!(c.cmd(["SET", &format!("c{i}"), "1"]).await.unwrap(), Reply::Ok);
                    assert_eq!(other.cmd(["SET", &format!("d{i}"), "1"]).await.unwrap(), Reply::Ok);
                }
            }
        }
        let (primary, replica) = both(&mut c, &mut r).await;
        assert_eq!(replica, primary, "{next}");
    }
}

/// A server of somebody's own, outside, whose replication offset is at `offset`: 200 keys in three
/// logical databases, and a function library.
async fn outside(offset: u64) -> (Arc<redis_server::Database>, std::net::SocketAddr, RespClient) {
    let db = redis_server::Database::new("outside", Default::default(), 1);
    let at = redis_server::start_single(db.clone(), None).await.unwrap();
    let mut o = RespClient::connect(at).await.unwrap();
    for i in 0..200 {
        assert_eq!(o.cmd(["SELECT", &(i % 3 * 2).to_string()]).await.unwrap(), Reply::Ok);
        assert_eq!(o.cmd(["SET", &format!("k{i}"), "from outside"]).await.unwrap(), Reply::Ok);
    }
    assert!(!o.cmd(["FUNCTION", "LOAD", "#!lua name=lib\nredis.register_function('f', function() return 1 end)"]).await.unwrap().is_error());
    db.set_offset(offset);
    (db, at, o)
}

/// Follow `at`, until the link is up.
async fn follow(c: &mut RespClient, at: std::net::SocketAddr) {
    assert!(!c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap().is_error());
    for _ in 0..600 {
        if format!("{:?}", c.cmd(["ROLE"]).await.unwrap()).contains("\"connected\"") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the link never came up: {:?}", c.cmd(["ROLE"]).await);
}

/// Following an outside primary (REPLICAOF), its data is a database's own once the link is up: it's
/// there after an unload, with what came since, whatever the database had before and however far the
/// two servers' offsets are apart. Not a step of it needs the log to have grown.
#[tokio::test]
async fn a_copy_of_an_outside_primary_is_there_after_an_unload() {
    for (own, offset) in [(0, 0), (0, 50_000_000), (5, 0), (5, 300), (400, 0), (400, 9_000), (400, 50_000_000)] {
        let case = format!("{own} keys of its own, offset {offset}");
        let e = env().await;
        let (_server, at, mut o) = outside(offset).await;
        let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
        let id = db["id"].as_str().unwrap().to_string();
        let mut c = e.connect(&token(&db)).await;
        for i in 0..own {
            assert_eq!(c.cmd(["SET", &format!("own{i}"), "x"]).await.unwrap(), Reply::Ok);
        }
        follow(&mut c, at).await;
        let again = async || {
            assert!(e.control.node.evict(&id).await.unwrap(), "{case}");
            e.connect(&token(&db)).await
        };
        // Right away, as a move or a sleep may come.
        c = again().await;
        assert_eq!(databases(&mut c).await, databases(&mut o).await, "{case}: unloaded as the link was up");
        assert_eq!(c.cmd(["FCALL", "f", "0"]).await.unwrap(), Reply::Int(1), "{case}");
        // A second full copy, over the first; then the primary's stream, which names a logical database once.
        follow(&mut c, at).await;
        assert_eq!(o.cmd(["SELECT", "3"]).await.unwrap(), Reply::Ok);
        for k in ["s1", "s2"] {
            assert_eq!(o.cmd(["SET", k, "streamed"]).await.unwrap(), Reply::Ok);
        }
        let (primary, copy) = both(&mut o, &mut c).await;
        assert_eq!(copy, primary, "{case}: streamed");
        // A primary of its own from here on: what it acknowledges is there, too.
        assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
        for (db, k) in [("3", "mine"), ("0", "mine"), ("0", "mine2")] {
            assert_eq!(c.cmd(["SELECT", db]).await.unwrap(), Reply::Ok);
            assert_eq!(c.cmd(["SET", k, "acknowledged"]).await.unwrap(), Reply::Ok);
        }
        let had = databases(&mut c).await;
        assert_eq!(had.len(), 205, "{case}");
        for _ in 0..2 {
            c = again().await;
            assert_eq!(databases(&mut c).await, had, "{case}: with writes of its own");
        }
    }
}

/// The moments before a copy of an outside primary are still there to go back to, and those after it,
/// for a branch and a restore in place. A read replica of the database takes the copy over.
#[tokio::test]
async fn a_database_can_go_back_to_before_a_copy() {
    let e = env().await;
    let (_server, at, mut o) = outside(9_000).await;
    let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
    let id = db["id"].as_str().unwrap().to_string();
    let mut c = e.connect(&token(&db)).await;
    for i in 0..30 {
        assert_eq!(c.cmd(["SET", &format!("own{i}"), "x"]).await.unwrap(), Reply::Ok);
    }
    let rep = e.post(&format!("/v1/redis/databases/{id}/replicas"), json!({})).await;
    let mut r = e.connect(&token(&rep)).await;
    let own = databases(&mut c).await;
    let second = async || {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let at = redis_control::control::now();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        at
    };
    let before = second().await;
    follow(&mut c, at).await;
    let copied = databases(&mut o).await;
    let (primary, replica) = both(&mut c, &mut r).await;
    assert_eq!(replica, primary, "the replica");
    let after = second().await;
    assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "later", "x"]).await.unwrap(), Reply::Ok);
    for (at, want) in [(before, &own), (after, &copied)] {
        let br = e.post(&format!("/v1/redis/databases/{id}/branches"), json!({"name": format!("at-{at}"), "at": at})).await;
        let mut b = e.connect(&token(&br)).await;
        assert_eq!(&databases(&mut b).await, want, "a branch at {at} (before {before}, after {after})");
    }
    for (at, want) in [(after, &copied), (before, &own)] {
        e.post(&format!("/v1/redis/databases/{id}/restore"), json!({"at": at})).await;
        let mut c = e.connect(&token(&db)).await;
        assert_eq!(&databases(&mut c).await, want, "restored to {at} (before {before}, after {after})");
    }
}

/// A copy that can't be stored isn't one. While storage takes no snapshot, the database keeps what it
/// has. While it takes only the manifest not, the link isn't up, and nothing written after the copy is
/// acknowledged as durable. What's stored is the state from before all the time, and storage taking
/// writes again is enough for everything to be there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_cant_be_stored_is_none() {
    use std::os::unix::fs::PermissionsExt;
    for snapshots in [false, true] {
        let e = env().await;
        let (_server, at, mut o) = outside(9_000).await;
        let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
        let id = db["id"].as_str().unwrap().to_string();
        let mut c = e.connect(&token(&db)).await;
        for i in 0..5 {
            assert_eq!(c.cmd(["SET", &format!("own{i}"), "x"]).await.unwrap(), Reply::Ok);
        }
        let own = databases(&mut c).await;
        let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return eprintln!("skipped: needs a local store") };
        let home = root.join("redis/db").join(&id);
        if snapshots {
            std::fs::create_dir_all(home.join("snap")).unwrap();
        }
        let writable = |yes: bool| std::fs::set_permissions(&home, std::fs::Permissions::from_mode(if yes { 0o755 } else { 0o555 })).unwrap();
        writable(false);
        if std::fs::write(home.join("probe"), "").is_ok() {
            return eprintln!("skipped: needs a user whose folder rights count");
        }
        let stored = async || {
            let fresh = redis_server::Database::new("stored", Default::default(), 1);
            let at = redis_server::start_single(fresh.clone(), None).await.unwrap();
            redis_server::persist::restore_at(e.control.objects(), &id, &fresh, redis_server::persist::Until::LATEST, e.control.shipper.codec().as_deref()).await.unwrap();
            databases(&mut RespClient::connect(at).await.unwrap()).await
        };
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let role = format!("{:?}", c.cmd(["ROLE"]).await.unwrap());
            assert!(!role.contains("\"connected\""), "snapshots: {snapshots}: {role}");
        }
        let copied = databases(&mut o).await;
        assert_eq!(databases(&mut c).await, if snapshots { copied.clone() } else { own.clone() }, "snapshots: {snapshots}");
        assert_eq!(stored().await, own, "snapshots: {snapshots}");
        // No replica any more, and a write of its own.
        assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
        let mut had = databases(&mut c).await;
        assert_eq!(c.cmd(["SELECT", "0"]).await.unwrap(), Reply::Ok);
        let mut write = tokio::spawn(async move { (c.cmd(["SET", "mine", "x"]).await.unwrap(), c).0 });
        let early = tokio::time::timeout(Duration::from_secs(2), &mut write).await;
        assert_eq!(early.is_err(), snapshots, "snapshots: {snapshots}: {early:?}");
        had.insert("0:mine".into(), had.values().next().unwrap().replace("from outside", "x"));
        if snapshots {
            assert_eq!(stored().await, own);
        }
        writable(true);
        if snapshots {
            assert_eq!(tokio::time::timeout(Duration::from_secs(20), write).await.expect("acknowledged in the end").unwrap(), Reply::Ok);
        }
        assert_eq!(stored().await, had, "snapshots: {snapshots}");
        assert!(e.control.node.evict(&id).await.unwrap());
        let mut c = e.connect(&token(&db)).await;
        assert_eq!(databases(&mut c).await, had, "snapshots: {snapshots}: loaded again");
    }
}

/// Whoever runs a long script on a database that takes a copy waits for it alone: writes to another
/// database of the node are stored and acknowledged meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_holds_up_no_other_database() {
    let e = env().await;
    let (_server, at, _o) = outside(9_000).await;
    let [busy, other] = [e.post("/v1/redis/databases", json!({"name": "busy", "durability": "sync"})).await, e.post("/v1/redis/databases", json!({"name": "other", "durability": "sync"})).await];
    let (mut c, mut d) = (e.connect(&token(&busy)).await, e.connect(&token(&other)).await);
    assert_eq!(d.cmd(["SET", "k", "0"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
    let db = e.control.node.get_loaded(busy["id"].as_str().unwrap()).unwrap();
    // The engine is taken again and again, wherever the copy is.
    let held = std::thread::spawn(move || {
        for _ in 0..2 {
            let _engine = db.engine(0);
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    let mut slowest = Duration::ZERO;
    let mut n = 0;
    while !held.is_finished() {
        n += 1;
        let began = std::time::Instant::now();
        assert_eq!(d.cmd(["SET", "k", &n.to_string()]).await.unwrap(), Reply::Ok);
        slowest = slowest.max(began.elapsed());
    }
    // (A slow machine takes a while for one; waiting for the engine would take the two seconds.)
    assert!(slowest < Duration::from_millis(1500), "{n} writes, the slowest took {slowest:?}");
    follow(&mut c, at).await;
}

/// A database that's unloaded, and loaded again at once, while it takes a copy has all of it or its own
/// data from before, and the same after another load. (How many of each depends on the machine.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unload_during_a_copy_leaves_one_state_or_the_other() {
    let (_server, at, mut o) = outside(9_000).await;
    let copied = databases(&mut o).await;
    let (mut before, mut after) = (0, 0);
    for ms in (0..60).map(|i| i * 3) {
        let e = env().await;
        let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync"})).await;
        let id = db["id"].as_str().unwrap().to_string();
        let mut c = e.connect(&token(&db)).await;
        for i in 0..5 {
            assert_eq!(c.cmd(["SET", &format!("own{i}"), "x"]).await.unwrap(), Reply::Ok);
        }
        let own = databases(&mut c).await;
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
        tokio::time::sleep(Duration::from_millis(ms)).await;
        assert!(e.control.node.evict(&id).await.unwrap());
        let mut c = e.connect(&token(&db)).await;
        let has = databases(&mut c).await;
        assert!(has == own || has == copied, "after {ms} ms: {} keys, neither its own nor the copy", has.len());
        if has == own { before += 1 } else { after += 1 }
        assert_eq!(c.cmd(["SELECT", "0"]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["SET", "mine", "x"]).await.unwrap(), Reply::Ok);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(e.control.node.evict(&id).await.unwrap());
        let again = databases(&mut e.connect(&token(&db)).await).await;
        assert_eq!(again.len(), has.len() + 1, "after {ms} ms: loaded again");
        assert!(has.iter().all(|(k, v)| again.get(k) == Some(v)), "after {ms} ms: loaded again");
    }
    eprintln!("{before} before the copy, {after} after it");
}

/// A primary that has more than the database may hold is refused, whether it says so at once or only
/// its data does (it's sent compressed). The database keeps its own, and INFO says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_larger_than_the_database_may_be_is_refused() {
    for compressible in [false, true] {
        let e = env().await;
        let (_server, at, mut o) = outside(0).await;
        for i in 0..40u32 {
            let mut x = i.wrapping_mul(2_654_435_761) | 1;
            let v: String = (0..500_000).map(|_| if compressible { 'x' } else { x ^= x << 13; x ^= x >> 17; x ^= x << 5; char::from(33 + (x % 90) as u8) }).collect();
            assert_eq!(o.cmd(["SET", &format!("big{i}"), &v]).await.unwrap(), Reply::Ok);
        }
        let db = e.post("/v1/redis/databases", json!({"name": "app", "durability": "sync", "max_memory_mb": 16})).await;
        let mut c = e.connect(&token(&db)).await;
        assert_eq!(c.cmd(["SET", "own", "x"]).await.unwrap(), Reply::Ok);
        let own = databases(&mut c).await;
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
        let mut info = String::new();
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let Reply::Bulk(b) = c.cmd(["INFO", "replication"]).await.unwrap() else { panic!("no INFO") };
            info = String::from_utf8_lossy(&b).into_owned();
            assert!(!info.contains("master_link_status:up"), "{info}");
            if info.contains("master_sync_refused:") {
                break;
            }
        }
        assert!(info.contains("master_sync_refused:the primary's data takes more than the 16 MB of memory this database may have"), "compressible: {compressible}: {info}");
        assert_eq!(databases(&mut c).await, own, "compressible: {compressible}");
        // There's room now: whoever asks again doesn't wait until it's tried by itself.
        assert_eq!(o.cmd(["FLUSHALL"]).await.unwrap(), Reply::Ok);
        assert_eq!(o.cmd(["SET", "small", "x"]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if databases(&mut c).await == databases(&mut o).await {
                break;
            }
        }
        assert_eq!(databases(&mut c).await, databases(&mut o).await, "compressible: {compressible}");
    }
}
