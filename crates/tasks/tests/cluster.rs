//! Many workers on one store: work spreads, nothing is lost when a worker dies or drains,
//! and nothing is delivered twice in normal operation.

mod common;

use common::*;
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;

fn ids_seen(recv: &Receiver, path: &str) -> HashMap<String, usize> {
    let mut seen = HashMap::new();
    for h in recv.hits(path) {
        *seen.entry(h.header("roll-message-id").unwrap()).or_insert(0) += 1;
    }
    seen
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_spreads_without_duplicates() {
    let env = env().await;
    let b = env.node(|_| {}).await;
    let c = env.node(|_| {}).await;
    eventually(3000, "three live workers", || async {
        let s = env.get("/stats").await;
        s["nodes"].as_array().unwrap().len() == 3
    })
    .await;
    // Every lane has exactly one owner.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let s = env.get("/stats").await;
    let lanes: u64 = s["nodes"].as_array().unwrap().iter().map(|n| n["lanes"].as_u64().unwrap()).sum();
    assert_eq!(lanes, 4, "4 shards split across 3 workers: {s}");

    let recv = Receiver::start().await;
    let n = 300;
    let mut ids = Vec::new();
    for i in 0..n {
        ids.push(env.publish(json!({ "url": recv.url("/many"), "body": format!("{i}") })).await);
    }
    recv.wait("/many", n, 20_000).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = ids_seen(&recv, "/many");
    assert_eq!(seen.len(), n);
    assert!(seen.values().all(|c| *c == 1), "duplicates: {:?}", seen.iter().filter(|(_, c)| **c > 1).collect::<Vec<_>>());
    drop((b, c));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_worker_loses_nothing() {
    let env = env().await;
    let mut b = env.node(|_| {}).await;
    let _c = env.node(|_| {}).await;
    eventually(3000, "three workers", || async { env.get("/stats").await["nodes"].as_array().unwrap().len() == 3 }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let recv = Receiver::start().await;
    recv.on("/slow", Rule { delay_ms: 700, ..Default::default() });
    let mut ids = Vec::new();
    for _ in 0..40 {
        ids.push(env.publish(json!({ "url": recv.url("/slow") })).await);
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    // Kill one worker mid-delivery: no drain, no hand-back.
    b.worker.take().unwrap().kill();
    for id in &ids {
        env.wait_state(id, "delivered", 15_000).await;
    }
    let seen = ids_seen(&recv, "/slow");
    assert_eq!(seen.len(), 40, "every message arrived");
    eventually(5000, "the dead worker to drop out", || async { env.get("/stats").await["nodes"].as_array().unwrap().len() == 2 }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn draining_hands_work_back() {
    let env = env_with(|c| c.drain_ms = 200).await;
    let recv = Receiver::start().await;
    // Each path fails the call that's cut and the one after it: with one retry, only a cut call
    // that uses up none gets to the third.
    let work = Rule { delay_ms: 1200, fail_times: 2, ..Default::default() };
    for path in ["/a", "/b", "/first", "/alone"] {
        recv.on(path, work.clone());
    }
    for path in ["/long", "/own"] {
        recv.on(path, Rule { delay_ms: 20_000, ..Default::default() });
    }
    let call = |path: &str, more: serde_json::Value| {
        let mut body = json!({ "url": recv.url(path), "timeout": "2s", "retries": 1 });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        body
    };
    let line = json!({ "queue": "line", "group": "g" });
    let one = json!({ "flow": { "key": "one", "parallelism": 1 } });
    let mut cut = Vec::new();
    for (path, more) in [("/a", json!({})), ("/b", json!({})), ("/first", line.clone()), ("/alone", one.clone())] {
        cut.push((path, env.publish(call(path, more)).await));
        recv.wait(path, 1, 5000).await;
    }
    let long = env.publish(call("/long", json!({ "timeout": "1h" }))).await;
    recv.wait("/long", 1, 5000).await;
    let own = env.publish(call("/own", json!({ "timeout": "10s" }))).await;
    recv.wait("/own", 1, 5000).await;
    // What waits for one of them: the next in its line, and the next with its key.
    let behind = [("/first", env.publish(call("/second", line)).await), ("/alone", env.publish(call("/other", one)).await)];
    for (_, id) in &behind {
        eventually(5_000, "its turn refused", || async { env.message(id).await["deferrals"].as_u64() > Some(0) }).await;
        assert!(env.message(id).await.get("held_until").is_none(), "what runs normally can end any moment");
    }

    // Deploy: the old worker drains, a new one takes over.
    env.shutdown().await;
    for (path, id) in &cut {
        let m = env.message(id).await;
        let first = recv.hits(path)[0].at;
        assert_eq!((&m["state"], &m["attempts"], &m["cut"]), (&json!("active"), &json!(1), &json!([1])), "still under way: {m}");
        assert!((first + 1_500..=first + 2_000).contains(&m["due_at"].as_i64().unwrap()), "due when its timeout is over: {m}");
        let log = &m["attempts_log"][0];
        assert_eq!((&log["cut"], &log["next_at"]), (&json!(true), &m["due_at"]), "{log}");
        assert!(log["error"].as_str().unwrap().starts_with("roll moved to another server during this call"), "{log}");
    }
    for (path, id) in &behind {
        let (_, first) = cut.iter().find(|(p, _)| p == path).unwrap();
        assert_eq!(env.message(id).await["held_until"], env.message(first).await["due_at"], "it says until when it waits for {path}");
    }
    let m = env.message(&long).await;
    assert!(m["due_at"].as_i64().unwrap() < tasks::model::now_ms() + 7_000, "no later than after a crash: {m}");
    let (m, first) = (env.message(&own).await, recv.hits("/own")[0].at);
    assert!((first + 9_500..=first + 10_000).contains(&m["due_at"].as_i64().unwrap()), "later than its lease, for its whole timeout: {m}");
    env.post("/messages/cancel", json!({ "ids": [long, own] })).await;

    let started = env.publish(json!({ "url": recv.url("/new") })).await;
    let _next = env.node(|_| {}).await;
    env.wait_state(&started, "delivered", 5_000).await;
    for (path, id) in &cut {
        let m = env.wait_state(id, "delivered", 15_000).await;
        let hits = recv.hits(path);
        assert_eq!(hits.len(), 3, "{path}: the cut call used up no retry: {m}");
        // The first call's own work took 1.2 s, and roll gave it 2 s.
        assert!(hits[1].at - hits[0].at >= 1_500, "{path} was sent again after {} ms", hits[1].at - hits[0].at);
        let said: Vec<_> = hits.iter().map(|h| h.header("roll-retried").unwrap()).collect();
        assert_eq!(said, ["0", "1", "2"], "{path}: a repeat says it's one");
        let allowed: Vec<_> = hits.iter().map(|h| h.header("roll-retries").unwrap()).collect();
        assert_eq!(allowed, ["1", "2", "2"], "{path}: and never more than there can be");
        assert!(hits.iter().all(|h| h.header("webhook-id").as_deref() == Some(id.as_str())), "the message keeps its id");
    }
    let end = recv.hits("/first")[2].at + 1_200;
    assert!(recv.wait("/second", 1, 5_000).await[0].at >= end - 50, "its line waits for a cut call to be over");
    let (cut, other) = (recv.hits("/alone"), recv.wait("/other", 1, 5_000).await[0].at);
    assert!(other - cut[0].at >= 1_500, "a cut call keeps its place");

    // One failure each, not two; and the repeat isn't counted as one more delivery.
    eventually(5_000, "the usage", || async {
        let u = env.get("/usage?days=1").await["total"].clone();
        (u["failed_attempts"].clone(), u["dead"].clone(), u["deliveries"].clone(), u["delivered"].clone())
            == (json!(4), json!(0), json!(4 * 2 + 2 + 3), json!(4 + 3))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_canceled_call_keeps_its_place_through_a_drain() {
    let env = env_with(|c| c.drain_ms = 200).await;
    let recv = Receiver::start().await;
    recv.on("/running", Rule { delay_ms: 20_000, ..Default::default() });
    let one = json!({ "key": "one", "parallelism": 1 });
    let running = env.publish(json!({ "url": recv.url("/running"), "timeout": "4s", "flow": one })).await;
    let began = recv.wait("/running", 1, 5_000).await[0].at;
    let behind = env.publish(json!({ "url": recv.url("/behind"), "flow": one })).await;
    eventually(3_000, "its turn refused", || async { env.message(&behind).await["deferrals"].as_u64() > Some(0) }).await;
    // Canceling stops no call: whoever got it may work on it until its timeout is over.
    env.post("/messages/cancel", json!({ "ids": [running] })).await;
    env.shutdown().await;
    let m = env.message(&running).await;
    assert_eq!(m["state"], "canceled", "{m}");
    assert_eq!(env.message(&behind).await["held_until"], m["due_at"], "it says until when it waits");
    let _next = env.node(|_| {}).await;
    let second = recv.wait("/behind", 1, 10_000).await[0].at;
    assert!(second - began >= 3_500, "never two at once: the next went out after {} ms", second - began);
    assert_eq!(recv.hits("/running").len(), 1, "a canceled one isn't sent again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_goes_on_after_a_drain_cut_its_call() {
    let env = env_with(|c| {
        c.drain_ms = 200;
        c.run_timeout_ms = 2_000;
    })
    .await;
    let app = MockApp::start("cut").await;
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    app.function(json!({ "id": "charge", "retries": 1, "concurrency": [{ "limit": 1 }], "triggers": [] }), move |ctx| {
        if ctx.event["data"]["next"] == true {
            return Ok(json!("next"));
        }
        let began = tasks::model::now_ms();
        std::thread::sleep(Duration::from_millis(1_200));
        let mut seen = seen.lock().unwrap();
        seen.push((began, tasks::model::now_ms(), ctx.attempt));
        if seen.len() < 3 { Err(Stop::Error { message: "not yet".into(), retriable: true }) } else { Ok(json!("done")) }
    });
    app.sync(&env).await;
    let run = env.post("/functions/charge/invoke", json!({})).await["run_id"].as_str().unwrap().to_string();
    eventually(5_000, "the first call", || async { app.calls("charge").len() == 1 }).await;
    let next = env.post("/functions/charge/invoke", json!({ "data": { "next": true } })).await["run_id"].as_str().unwrap().to_string();
    let call = async |run: &str| env.get(&format!("/runs/{run}")).await["messages"][0].clone();
    assert!(call(&next).await.get("held_until").is_none(), "what runs normally can end any moment");
    env.shutdown().await;
    let first = call(&run).await;
    assert_eq!(first["cut"], json!([1]), "the run's history knows");
    assert_eq!(call(&next).await["held_until"], first["due_at"], "and so does the run behind it");
    let _next = env.node(|c| c.run_timeout_ms = 2_000).await;
    let r = env.wait_run(&run, 15_000).await;
    assert_eq!(r["status"], "completed", "the cut call used up no retry: {r}");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.iter().map(|c| c.2).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(calls.windows(2).all(|c| c[1].0 >= c[0].1), "never two at once: {calls:?}");
    assert_eq!(env.wait_run(&next, 15_000).await["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn draining_waits_for_short_deliveries() {
    let env = env_with(|c| c.drain_ms = 3000).await;
    let recv = Receiver::start().await;
    recv.on("/short", Rule { delay_ms: 400, ..Default::default() });
    let id = env.publish(json!({ "url": recv.url("/short") })).await;
    recv.wait("/short", 1, 5000).await;
    env.shutdown().await;
    assert_eq!(env.message(&id).await["state"], "delivered", "finished during the drain");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_deliveries_keep_their_lease() {
    // Lease 400ms, delivery 3s: heartbeats must keep extending it, or another worker would
    // deliver the same message again.
    let env = env_with(|c| c.lease_ms = 400).await;
    let _b = env.node(|c| c.lease_ms = 400).await;
    let recv = Receiver::start().await;
    recv.on("/marathon", Rule { delay_ms: 3000, ..Default::default() });
    let id = env.publish(json!({ "url": recv.url("/marathon"), "timeout": "10s" })).await;
    recv.wait("/marathon", 1, 3000).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let m = env.message(&id).await;
    assert_eq!(m["state"], "active");
    assert!(m["due_at"].as_i64().unwrap() > tasks::model::now_ms(), "lease kept alive: {m}");
    env.wait_state(&id, "delivered", 10_000).await;
    assert_eq!(recv.hits("/marathon").len(), 1);
    assert_eq!(env.message(&id).await["attempts"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn api_only_nodes_publish_for_workers() {
    // An API node without a worker (like the Lambda deployment) still gets work delivered.
    let env = env().await;
    let api_node = tasks::Tasks::new(fast_config(), env.store.clone()).await.unwrap();
    let recv = Receiver::start().await;
    let out = api_node
        .publish(tasks::PublishRequest { url: Some(recv.url("/via-api")), ..Default::default() })
        .await
        .unwrap();
    recv.wait("/via-api", 1, 5000).await;
    env.wait_state(&out[0].message_id, "delivered", 3000).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn api_nodes_pick_up_changes_made_elsewhere() {
    // Like two warm Lambdas: B has no worker heartbeat, yet sees keys, apps and usage from A.
    let env = env_with(|c| c.token = Some("admin".into())).await;
    let b = tasks::Tasks::new(
        { let mut c = fast_config(); c.token = Some("admin".into()); c.refresh_ms = 300; c },
        env.store.clone(),
    )
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_url = format!("http://{}/v1/tasks", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, tasks::api::router(b.clone())).into_future());
    let http = reqwest::Client::new();
    let on_b = |method: reqwest::Method, path: &str, token: &str| http.request(method, format!("{b_url}{path}")).bearer_auth(token.to_string());
    tokio::time::sleep(Duration::from_millis(350)).await;

    // A key minted on A works on B right away …
    let key = env.post("/api-keys", json!({ "name": "ci" })).await;
    let token = key["token"].as_str().unwrap();
    assert_eq!(on_b(reqwest::Method::GET, "/queues", token).send().await.unwrap().status(), 200);
    // … and stops working there soon after it's revoked.
    env.delete(&format!("/api-keys/{}", key["id"].as_str().unwrap())).await;
    eventually(3000, "the revoked key to be refused on B", || async {
        on_b(reqwest::Method::GET, "/queues", token).send().await.unwrap().status() == 401
    })
    .await;

    // An app synced through A: events sent to B start its functions.
    let app = MockApp::start("elsewhere").await;
    app.function(json!({ "id": "pong", "triggers": [{ "event": "ping" }] }), |ctx| Ok(ctx.event["data"].clone()));
    app.sync(&env).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let sent = on_b(reqwest::Method::POST, "/events", "admin").json(&json!({ "name": "ping", "data": 1 })).send().await.unwrap();
    assert_eq!(sent.status(), 201);
    eventually(5000, "a run from B's event", || async { env.runs("pong").await.iter().any(|r| r["status"] == "completed") }).await;

    // Usage counted on B shows up in reports.
    for _ in 0..3 {
        let r = on_b(reqwest::Method::POST, "/publish", "admin").json(&json!({ "url": "http://127.0.0.1:9/x", "delay": "1h" })).send().await.unwrap();
        assert!(r.status().is_success());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eventually(3000, "B's publishes in the usage report", || async {
        let _ = on_b(reqwest::Method::GET, "/health", "admin").send().await;
        let _ = on_b(reqwest::Method::GET, "/queues", "admin").send().await;
        env.get("/usage?days=1").await["total"]["published"].as_u64().unwrap() >= 3
    })
    .await;
}
