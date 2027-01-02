//! Durable workflows: steps, sleeps, events, invokes, retries, cancellation and flow control.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;
use tasks::model::now_ms;

fn run_id(v: &Value) -> String {
    v["run_id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn steps_are_memoised_and_run_once() {
    let env = env().await;
    let app = MockApp::start("shop").await;
    app.function(json!({ "id": "checkout", "triggers": [{ "event": "order.created" }] }), |ctx| {
        let order = ctx.event["data"]["order"].clone();
        let charge = ctx.run("charge", || Ok(json!({ "charged": 42 })))?;
        ctx.effect("after-charge");
        let email = ctx.run("email", || Ok(json!("sent")))?;
        Ok(json!({ "order": order, "charge": charge, "email": email }))
    });
    let synced = app.sync(&env).await;
    assert_eq!(synced["functions"][0]["id"], "checkout");
    assert_eq!(synced["sdk"], "mock");

    let sent = env.post("/events", json!({ "name": "order.created", "data": { "order": 7 } })).await;
    let event_id = sent["ids"][0].as_str().unwrap().to_string();
    eventually(5000, "a run", || async { !env.runs("checkout").await.is_empty() }).await;
    let run = env.runs("checkout").await.remove(0);
    let run = env.wait_run(run["id"].as_str().unwrap(), 5000).await;
    assert_eq!(run["status"], "completed");
    assert_eq!(run["output"], json!({ "order": 7, "charge": { "charged": 42 }, "email": "sent" }));
    let steps = run["steps"].as_array().unwrap();
    assert_eq!(steps.iter().map(|s| s["id"].as_str().unwrap()).collect::<Vec<_>>(), vec!["charge", "email"]);
    // One call per step plus the final one; code after a step runs on every later call.
    assert_eq!(app.calls("checkout").len(), 3);
    assert_eq!(app.effects("after-charge"), 2);
    let ev = env.get(&format!("/events/{event_id}")).await;
    assert_eq!(ev["runs"][0], run["id"]);
    // Every call is signed and carries the run.
    let call = &app.calls("checkout")[2];
    assert_eq!(call["steps"]["charge"]["data"], json!({ "charged": 42 }));
    assert_eq!(call["event"]["name"], "order.created");
    assert_eq!(call["run_id"], run["id"]);
}

/// `GET /events?after=`: the event log read forward, a run's failure included.
#[tokio::test(flavor = "multi_thread")]
async fn the_event_log_reads_forward_after_a_cursor() {
    let env = env().await;
    let app = MockApp::start("log").await;
    app.function(json!({ "id": "boom", "retries": 0, "triggers": [{ "event": "go" }] }), |_| Err(Stop::Error { message: "kaput".into(), retriable: false }));
    app.sync(&env).await;
    env.post("/events", json!({ "name": "before" })).await;
    // A reader that starts from now.
    let start = env.get("/events?latest=1").await;
    assert_eq!(start["events"], json!([]));
    let mut cursor = start["next"].as_u64().unwrap();
    env.post("/events", json!([{ "name": "a" }, { "name": "go" }, { "name": "b" }])).await;

    // Pages of two, oldest first, each read waiting for the next event, until the failure came by.
    let mut seen: Vec<Value> = Vec::new();
    let deadline = now_ms() + 10_000;
    while !seen.iter().any(|e| e["name"] == "roll/function.failed") {
        assert!(now_ms() < deadline, "the run's failure never reached the log: {seen:?}");
        let page = env.get(&format!("/events?after={cursor}&limit=2&wait=2")).await;
        let events = page["events"].as_array().unwrap();
        assert!(events.len() <= 2, "{page}");
        let next = page["next"].as_u64().unwrap();
        assert!(events.iter().all(|e| e["seq"].as_u64().unwrap() > cursor && e["seq"].as_u64().unwrap() <= next), "{page} after {cursor}");
        cursor = next;
        seen.extend(events.iter().cloned());
    }
    assert!(seen.windows(2).all(|p| p[0]["seq"].as_u64() < p[1]["seq"].as_u64()), "{seen:?}");
    assert_eq!(seen[..3].iter().map(|e| e["name"].as_str().unwrap()).collect::<Vec<_>>(), ["a", "go", "b"]);
    let failed = seen.iter().find(|e| e["name"] == "roll/function.failed").unwrap();
    assert_eq!(failed["data"]["function_id"], "boom");
    assert_eq!(failed["data"]["error"]["message"], "kaput");
    assert!(failed["at"].as_i64().unwrap() > 0 && failed["id"].as_str().unwrap().starts_with("evt_"), "{failed}");

    // Newest first is as it was, and the two don't mix.
    assert_eq!(env.get("/events?name=a").await["items"][0]["name"], "a");
    for mixed in ["/events?after=0&name=a", "/events?latest=1&after=3", "/events?wait=5"] {
        assert_eq!(env.call(Method::GET, mixed, None).await.0, StatusCode::BAD_REQUEST, "{mixed}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sleep_resumes_later() {
    let env = env().await;
    let app = MockApp::start("sleepy").await;
    app.function(json!({ "id": "nap", "triggers": [{ "event": "nap" }] }), |ctx| {
        let before = ctx.run("before", || Ok(json!(now_ms())))?;
        ctx.sleep("rest", 600)?;
        let after = ctx.run("after", || Ok(json!(now_ms())))?;
        Ok(json!({ "slept": after.as_i64().unwrap() - before.as_i64().unwrap() }))
    });
    app.sync(&env).await;
    let r = env.post("/functions/nap/invoke", json!({ "data": {} })).await;
    let id = run_id(&r);
    eventually(3000, "the run to sleep", || async { env.get(&format!("/runs/{id}")).await["status"] == "waiting" }).await;
    let run = env.get(&format!("/runs/{id}")).await;
    assert_eq!(run["pending"][0]["op"], "sleep");
    let run = env.wait_run(&id, 5000).await;
    assert_eq!(run["status"], "completed");
    assert!(run["output"]["slept"].as_i64().unwrap() >= 590, "{run}");
}

#[tokio::test(flavor = "multi_thread")]
async fn wait_for_event_matches_and_times_out() {
    let env = env().await;
    let app = MockApp::start("approvals").await;
    app.function(json!({ "id": "approve", "triggers": [{ "event": "invoice.created" }] }), |ctx| {
        let paid = ctx.wait_for_event("paid", "invoice.paid", Some("data.invoice"), None, 1500)?;
        Ok(json!({ "paid": paid }))
    });
    app.function(json!({ "id": "big", "triggers": [{ "event": "deal.created" }] }), |ctx| {
        let e = ctx.wait_for_event("signed", "deal.signed", None, Some("async.data.amount >= event.data.min"), 3000)?;
        Ok(json!(e["data"]["amount"]))
    });
    app.sync(&env).await;
    env.post("/events", json!([
        { "name": "invoice.created", "data": { "invoice": "A" } },
        { "name": "invoice.created", "data": { "invoice": "B" } },
    ]))
    .await;
    eventually(5000, "two waiting runs", || async {
        env.runs("approve").await.iter().filter(|r| r["status"] == "waiting").count() == 2
    })
    .await;
    // An event for another invoice doesn't match; then A's arrives.
    env.post("/events", json!({ "name": "invoice.paid", "data": { "invoice": "Z" } })).await;
    env.post("/events", json!({ "name": "invoice.paid", "data": { "invoice": "A", "amount": 10 } })).await;
    let runs = env.runs("approve").await;
    let by_invoice = |inv: &str| runs.iter().find(|r| r["events"][0]["data"]["invoice"] == inv).unwrap()["id"].as_str().unwrap().to_string();
    let a = env.wait_run(&by_invoice("A"), 5000).await;
    assert_eq!(a["output"]["paid"]["data"], json!({ "invoice": "A", "amount": 10 }));
    // B times out with null.
    let b = env.wait_run(&by_invoice("B"), 5000).await;
    assert_eq!(b["status"], "completed");
    assert_eq!(b["output"]["paid"], Value::Null);

    // `if` expressions compare the run's event with the incoming one.
    env.post("/events", json!({ "name": "deal.created", "data": { "min": 100 } })).await;
    eventually(5000, "a waiting deal", || async { env.runs("big").await.first().is_some_and(|r| r["status"] == "waiting") }).await;
    env.post("/events", json!({ "name": "deal.signed", "data": { "amount": 50 } })).await;
    env.post("/events", json!({ "name": "deal.signed", "data": { "amount": 150 } })).await;
    let id = env.runs("big").await[0]["id"].as_str().unwrap().to_string();
    assert_eq!(env.wait_run(&id, 5000).await["output"], 150);
}

#[tokio::test(flavor = "multi_thread")]
async fn invoke_returns_the_child_result() {
    let env = env().await;
    let app = MockApp::start("math").await;
    app.function(json!({ "id": "double", "triggers": [] }), |ctx| {
        let n = ctx.event["data"]["n"].as_i64().unwrap();
        let v = ctx.run("calc", || Ok(json!(n * 2)))?;
        Ok(v)
    });
    app.function(json!({ "id": "fails", "retries": 0, "triggers": [] }), |_| Err(Stop::Error { message: "nope".into(), retriable: false }));
    app.function(json!({ "id": "parent", "triggers": [{ "event": "calc" }] }), |ctx| {
        let a = ctx.invoke("a", "double", json!({ "n": 21 }), None)?;
        let b = ctx.invoke("b", "fails", json!({}), None)?;
        Ok(json!({ "a": a.ok(), "b_failed": b.is_err(), "b_error": b.err() }))
    });
    app.sync(&env).await;
    env.post("/events", json!({ "name": "calc" })).await;
    eventually(5000, "parent run", || async { !env.runs("parent").await.is_empty() }).await;
    let id = env.runs("parent").await[0]["id"].as_str().unwrap().to_string();
    let run = env.wait_run(&id, 8000).await;
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(run["output"]["a"], 42);
    assert_eq!(run["output"]["b_failed"], true);
    assert_eq!(run["output"]["b_error"]["message"], "nope");
    let child = env.runs("double").await.remove(0);
    assert_eq!(child["parent"][0], id.as_str());
    assert_eq!(child["events"][0]["name"], "roll/function.invoked");
}

#[tokio::test(flavor = "multi_thread")]
async fn send_event_starts_other_functions() {
    let env = env().await;
    let app = MockApp::start("chain").await;
    app.function(json!({ "id": "first", "triggers": [{ "event": "start" }] }), |ctx| {
        let sent = ctx.send_event("emit", json!([{ "name": "next", "data": { "from": "first" } }]))?;
        Ok(sent)
    });
    app.function(json!({ "id": "second", "triggers": [{ "event": "next" }] }), |ctx| Ok(ctx.event["data"].clone()));
    app.sync(&env).await;
    env.post("/events", json!({ "name": "start" })).await;
    eventually(5000, "second to run", || async {
        env.runs("second").await.first().is_some_and(|r| r["status"] == "completed")
    })
    .await;
    assert_eq!(env.runs("second").await[0]["output"], json!({ "from": "first" }));
    let first = env.wait_run(env.runs("first").await[0]["id"].as_str().unwrap(), 3000).await;
    assert_eq!(first["output"]["ids"].as_array().unwrap().len(), 1);
    assert_eq!(env.runs("second").await.len(), 1, "sent once");
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_steps_in_one_call() {
    let env = env().await;
    let app = MockApp::start("fan").await;
    app.function(json!({ "id": "fan", "triggers": [{ "event": "fan" }] }), |ctx| {
        let parts = ctx.parallel(vec![
            ("a", Box::new(|| json!(1))),
            ("b", Box::new(|| json!(2))),
            ("c", Box::new(|| json!(3))),
        ])?;
        Ok(json!(parts.iter().map(|v| v.as_i64().unwrap()).sum::<i64>()))
    });
    app.sync(&env).await;
    let r = env.post("/functions/fan/invoke", json!({ "wait": "5s" })).await;
    assert_eq!(r["status"], "completed");
    assert_eq!(r["output"], 6);
    assert_eq!(app.calls("fan").len(), 2, "three steps reported together");
}

#[tokio::test(flavor = "multi_thread")]
async fn step_retries_then_surface_the_error() {
    let env = env().await;
    let app = MockApp::start("retry").await;
    app.function(json!({ "id": "flaky", "retries": 2, "triggers": [{ "event": "go" }] }), |ctx| {
        ctx.run("before", || Ok(json!(1)))?;
        // Always fails: retried twice, then the error is handed to the function.
        match ctx.try_run("unstable", || Err("boom".to_string()))? {
            Ok(_) => Ok(json!("ok")),
            Err(e) => Ok(json!({ "handled": e["message"] })),
        }
    });
    app.sync(&env).await;
    let r = env.post("/functions/flaky/invoke", json!({ "wait": "8s" })).await;
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["output"], json!({ "handled": "boom" }));
    let run = env.get(&format!("/runs/{}", r["id"].as_str().unwrap())).await;
    let step = run["steps"].as_array().unwrap().iter().find(|s| s["id"] == "unstable").unwrap().clone();
    assert_eq!(step["attempts"], 3, "first try + 2 retries");
    assert_eq!(run["step_attempts"]["unstable"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn step_backoff_holds_even_when_a_sibling_step_succeeds() {
    let env = env().await;
    let app = MockApp::start("pace").await;
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
    let seen = calls.clone();
    // Fixed 600ms backoff from the function definition (the server default is 50ms in tests).
    let def = json!({ "id": "pair", "retries": 2, "backoff": { "strategy": "fixed", "base_ms": 600, "max_ms": 600, "jitter": 0 }, "triggers": [] });
    app.function(def, move |ctx| {
        if let Some(Err(e)) = ctx.memo("bad") {
            return Ok(json!({ "handled": e["message"] }));
        }
        seen.lock().unwrap().push(now_ms());
        // Both steps run in one call; "ok" succeeds the first time, "bad" always fails.
        let mut ops = Vec::new();
        if ctx.memo("ok").is_none() {
            ops.push(json!({ "op": "run", "id": "ok", "data": 1 }));
        }
        ops.push(json!({ "op": "run", "id": "bad", "error": { "name": "Error", "message": "boom" } }));
        Err(Stop::Ops(ops))
    });
    app.sync(&env).await;
    let r = env.post("/functions/pair/invoke", json!({ "wait": "8s" })).await;
    assert_eq!(r["output"], json!({ "handled": "boom" }), "{r}");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3, "first try + 2 retries");
    for gap in calls.windows(2).map(|w| w[1] - w[0]) {
        assert!(gap >= 550, "each retry waits out its backoff: {calls:?}");
    }
    // Bad backoff settings are rejected at sync.
    let bad = MockApp::start("bad-backoff").await;
    bad.function(json!({ "id": "nope", "backoff": { "base_ms": 10, "max_ms": 5 }, "triggers": [] }), |_| Ok(json!(0)));
    let (s, _) = env.call(Method::POST, "/apps", Some(json!({ "url": bad.url }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_retry_the_call_then_fail_the_run_and_notify() {
    let env = env().await;
    let app = MockApp::start("fail").await;
    app.function(json!({ "id": "broken", "retries": 2, "triggers": [{ "event": "break" }] }), |_| {
        Err(Stop::Error { message: "kaput".into(), retriable: true })
    });
    app.function(json!({ "id": "on-failure", "triggers": [{ "event": "roll/function.failed", "if": "event.data.function_id == 'broken'" }] }), |ctx| {
        Ok(ctx.event["data"]["error"].clone())
    });
    app.sync(&env).await;
    env.post("/events", json!({ "name": "break" })).await;
    eventually(8000, "the failure handler", || async {
        env.runs("on-failure").await.first().is_some_and(|r| r["status"] == "completed")
    })
    .await;
    let failed = env.runs("broken").await.remove(0);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["message"], "kaput");
    assert_eq!(failed["stopped"], json!({ "at": "code", "after": 0 }));
    assert_eq!(app.calls("broken").len(), 3, "first call + 2 retries");
    assert_eq!(env.runs("on-failure").await[0]["output"]["message"], "kaput");

    // Non-retriable errors fail at once.
    app.function(json!({ "id": "fatal", "retries": 5, "triggers": [] }), |_| Err(Stop::Error { message: "fatal".into(), retriable: false }));
    app.sync(&env).await;
    let r = env.post("/functions/fatal/invoke", json!({ "wait": "5s" })).await;
    assert_eq!(r["status"], "failed");
    assert_eq!(app.calls("fatal").len(), 1);

    // Invoked runs fail the same way.
    let r = env.post("/functions/broken/invoke", json!({})).await;
    let id = run_id(&r);
    let run = env.wait_run(&id, 8000).await;
    assert_eq!(run["status"], "failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_on_events_and_by_hand() {
    let env = env().await;
    let app = MockApp::start("cancel").await;
    app.function(
        json!({ "id": "remind", "triggers": [{ "event": "cart.updated" }], "cancel_on": [{ "event": "cart.checkout", "match": "data.cart" }] }),
        |ctx| {
            ctx.sleep("wait", 60_000)?;
            Ok(json!("reminded"))
        },
    );
    app.sync(&env).await;
    env.post("/events", json!([{ "name": "cart.updated", "data": { "cart": 1 } }, { "name": "cart.updated", "data": { "cart": 2 } }])).await;
    eventually(5000, "two sleeping runs", || async {
        env.runs("remind").await.iter().filter(|r| r["status"] == "waiting").count() == 2
    })
    .await;
    env.post("/events", json!({ "name": "cart.checkout", "data": { "cart": 1 } })).await;
    let runs = env.runs("remind").await;
    let one = runs.iter().find(|r| r["events"][0]["data"]["cart"] == 1).unwrap();
    let two = runs.iter().find(|r| r["events"][0]["data"]["cart"] == 2).unwrap();
    let one = env.wait_run(one["id"].as_str().unwrap(), 3000).await;
    assert_eq!(one["status"], "canceled");
    assert!(one["error"]["message"].as_str().unwrap().contains("cart.checkout"));
    assert_eq!(env.get(&format!("/runs/{}", two["id"].as_str().unwrap())).await["status"], "waiting");

    let c = env.post(&format!("/runs/{}/cancel", two["id"].as_str().unwrap()), json!({})).await;
    assert_eq!(c["status"], "canceled");
    let (s, _) = env.call(Method::POST, &format!("/runs/{}/cancel", two["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Bulk cancel with a filter.
    env.post("/events", json!([{ "name": "cart.updated", "data": { "cart": 3 } }, { "name": "cart.updated", "data": { "cart": 4 } }])).await;
    eventually(5000, "new runs", || async { env.runs("remind").await.iter().filter(|r| r["status"] == "waiting").count() == 2 }).await;
    let r = env.post("/functions/remind/cancel", json!({ "if": "event.data.cart == 3" })).await;
    assert_eq!(r["canceled"], 1);
    let r = env.post("/functions/remind/cancel", json!({})).await;
    assert_eq!(r["canceled"], 1);
    assert!(env.runs("remind").await.iter().all(|r| r["status"] == "canceled"));
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrency_limits_runs() {
    let env = env().await;
    let app = MockApp::start("conc").await;
    let active = std::sync::Arc::new(std::sync::Mutex::new((0usize, 0usize)));
    let a2 = active.clone();
    app.function(json!({ "id": "one-at-a-time", "concurrency": [{ "limit": 1 }], "triggers": [{ "event": "job" }] }), move |_| {
        {
            let mut a = a2.lock().unwrap();
            a.0 += 1;
            a.1 = a.1.max(a.0);
        }
        std::thread::sleep(Duration::from_millis(60));
        a2.lock().unwrap().0 -= 1;
        Ok(json!("done"))
    });
    let keyed = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<String, (usize, usize)>::new()));
    let k2 = keyed.clone();
    app.function(
        json!({ "id": "per-user", "concurrency": [{ "limit": 1, "key": "event.data.user" }], "triggers": [{ "event": "user.job" }] }),
        move |ctx| {
            let user = ctx.event["data"]["user"].as_str().unwrap().to_string();
            {
                let mut m = k2.lock().unwrap();
                let e = m.entry(user.clone()).or_default();
                e.0 += 1;
                e.1 = e.1.max(e.0);
            }
            std::thread::sleep(Duration::from_millis(60));
            k2.lock().unwrap().get_mut(&user).unwrap().0 -= 1;
            Ok(json!(user))
        },
    );
    app.sync(&env).await;
    let events: Vec<Value> = (0..5).map(|_| json!({ "name": "job" })).collect();
    env.post("/events", json!(events)).await;
    let events: Vec<Value> = (0..6).map(|i| json!({ "name": "user.job", "data": { "user": if i % 2 == 0 { "ann" } else { "bob" } } })).collect();
    env.post("/events", json!(events)).await;
    eventually(10_000, "all runs", || async {
        env.runs("one-at-a-time").await.iter().filter(|r| r["status"] == "completed").count() == 5
            && env.runs("per-user").await.iter().filter(|r| r["status"] == "completed").count() == 6
    })
    .await;
    assert_eq!(active.lock().unwrap().1, 1);
    let k = keyed.lock().unwrap();
    assert_eq!(k["ann"].1, 1);
    assert_eq!(k["bob"].1, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn debounce_keeps_the_last_event() {
    let env = env().await;
    let app = MockApp::start("deb").await;
    app.function(
        json!({ "id": "sync-profile", "debounce": { "period_ms": 1000, "key": "event.data.user" }, "triggers": [{ "event": "profile.changed" }] }),
        |ctx| Ok(ctx.event["data"]["v"].clone()),
    );
    app.sync(&env).await;
    // No worker runs while the events go in, so they're all within one window however slow the
    // store is: a window is wall-clock time on the server, and a slow store (DynamoDB Local on a
    // busy runner) spaced even one request's events past it, closing it early.
    env.take_worker().unwrap().shutdown().await;
    let mut events: Vec<Value> = (1..=4).map(|v| json!({ "name": "profile.changed", "data": { "user": "u1", "v": v } })).collect();
    events.push(json!({ "name": "profile.changed", "data": { "user": "u2", "v": 99 } }));
    env.post("/events", json!(events)).await;
    let _worker = tasks::start(env.tasks.clone());
    eventually(10_000, "debounced runs", || async {
        let runs = env.runs("sync-profile").await;
        runs.len() >= 2 && runs.iter().all(|r| r["status"] == "completed")
    })
    .await;
    let runs = env.runs("sync-profile").await;
    let mut outputs: Vec<i64> = runs.iter().map(|r| r["output"].as_i64().unwrap_or(-1)).collect();
    outputs.sort();
    assert_eq!(outputs, vec![4, 99]);
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_by_size_and_timeout() {
    let env = env().await;
    let app = MockApp::start("batch").await;
    app.function(
        json!({ "id": "bulk-insert", "batch": { "max_size": 3, "timeout_ms": 500 }, "triggers": [{ "event": "row" }] }),
        |ctx| Ok(json!(ctx.events.iter().map(|e| e["data"]["n"].clone()).collect::<Vec<_>>())),
    );
    app.sync(&env).await;
    let rows: Vec<Value> = (1..=4).map(|n| json!({ "name": "row", "data": { "n": n } })).collect();
    env.post("/events", json!(rows)).await;
    eventually(5000, "two batches", || async {
        env.runs("bulk-insert").await.iter().filter(|r| r["status"] == "completed").count() == 2
    })
    .await;
    let mut outs: Vec<Value> = env.runs("bulk-insert").await.iter().map(|r| r["output"].clone()).collect();
    outs.sort_by_key(|o| o.as_array().unwrap().len());
    assert_eq!(outs, vec![json!([4]), json!([1, 2, 3])]);
}

/// An event that's too much for a function's expression doesn't start that one, and is in nobody's way: not in
/// another function's, nor in that of the events after it.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_too_large_for_an_expression_holds_up_nothing() {
    let env = env().await;
    let app = MockApp::start("large").await;
    let much = vec!["event.data.s"; 250].join(" + ");
    let n = |ctx: &mut common::Ctx| Ok(json!(ctx.events.iter().map(|e| e["data"]["n"].clone()).collect::<Vec<_>>()));
    let on = json!([{ "event": "row" }]);
    app.function(json!({ "id": "filtered", "triggers": [{ "event": "row", "if": format!("{much} != ''") }] }), n);
    app.function(json!({ "id": "batched", "batch": { "max_size": 2, "timeout_ms": 60_000 }, "concurrency": [{ "limit": 9, "key": much }], "triggers": on }), n);
    app.function(json!({ "id": "debounced", "debounce": { "period_ms": 200 }, "throttle": { "limit": 9, "period_ms": 1000, "key": much }, "triggers": on }), n);
    app.function(json!({ "id": "counted", "rate_limit": { "limit": 2, "period_ms": 60_000 }, "idempotency": format!("event.data.n + {much}"), "triggers": on }), n);
    app.function(json!({ "id": "other", "triggers": on }), n);
    app.sync(&env).await;
    for (n, size) in [(1, 900_000), (2, 3), (3, 3)] {
        env.post("/events", json!({ "name": "row", "data": { "n": n, "s": "a".repeat(size) } })).await;
    }
    for (id, outputs) in [("other", vec![json!([1]), json!([2]), json!([3])]), ("filtered", vec![json!([2]), json!([3])]), ("counted", vec![json!([2]), json!([3])]), ("batched", vec![json!([2, 3])]), ("debounced", vec![json!([3])])] {
        eventually(5000, id, || async { env.runs(id).await.iter().filter(|r| r["status"] == "completed").count() == outputs.len() }).await;
        let mut got: Vec<Value> = env.runs(id).await.iter().map(|r| r["output"].clone()).collect();
        got.sort_by_key(|o| o[0].as_i64());
        assert_eq!(got, outputs, "{id}");
    }
}

/// An event that many functions are asked about leaves room for everybody else in between. (On one thread, so
/// whoever holds it is seen.)
#[tokio::test]
async fn an_event_many_functions_look_at_lets_others_go_on() {
    let env = env().await;
    let app = MockApp::start("many").await;
    let cond = format!("{} == 1", vec!["event.data.n"; 200].join(" + "));
    for i in 0..1500 {
        app.function(json!({ "id": format!("f{i}"), "triggers": [{ "event": "row", "if": cond }] }), |_| Ok(json!(1)));
    }
    app.sync(&env).await;
    // (Without a worker: this is about the event alone.)
    env.take_worker().unwrap().shutdown().await;
    let longest = Arc::new(std::sync::Mutex::new(Duration::ZERO));
    let other = tokio::spawn({
        let longest = longest.clone();
        async move {
            let mut last = std::time::Instant::now();
            loop {
                tokio::task::yield_now().await;
                let mut l = longest.lock().unwrap();
                *l = l.max(last.elapsed());
                last = std::time::Instant::now();
            }
        }
    });
    tokio::task::yield_now().await;
    let began = std::time::Instant::now();
    env.post("/events", json!({ "name": "row", "data": { "n": 1 } })).await;
    let (all, longest) = (began.elapsed(), *longest.lock().unwrap());
    other.abort();
    println!("all of it {all:?}, the longest without a turn {longest:?}");
    assert!(longest * 4 < all, "{longest:?} of {all:?} without a turn for anybody else");
}

/// So does a worker that has many queues to look through, with nothing in them. (On one thread, as above.)
#[tokio::test]
async fn a_worker_with_many_queues_lets_others_go_on() {
    let env = env().await;
    let app = MockApp::start("idle").await;
    for i in 0..1500 {
        app.function(json!({ "id": format!("f{i}"), "triggers": [{ "event": "never" }] }), |_| Ok(json!(1)));
    }
    app.sync(&env).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (began, mut last, mut longest) = (std::time::Instant::now(), std::time::Instant::now(), Duration::ZERO);
    while began.elapsed() < Duration::from_secs(3) {
        tokio::task::yield_now().await;
        longest = longest.max(last.elapsed());
        last = std::time::Instant::now();
    }
    println!("the longest without a turn {longest:?}");
    assert!(longest < Duration::from_millis(200), "{longest:?} without a turn for anybody else");
}

#[tokio::test(flavor = "multi_thread")]
async fn idempotency_rate_limits_and_trigger_filters() {
    let env = env().await;
    let app = MockApp::start("limits").await;
    app.function(json!({ "id": "welcome", "idempotency": "event.data.user", "triggers": [{ "event": "signup" }] }), |_| Ok(json!(1)));
    app.function(
        json!({ "id": "limited", "rate_limit": { "limit": 2, "period_ms": 60000 }, "triggers": [{ "event": "ping" }] }),
        |_| Ok(json!(1)),
    );
    app.function(json!({ "id": "vip", "triggers": [{ "event": "signup", "if": "event.data.plan == 'pro'" }] }), |_| Ok(json!(1)));
    app.function(json!({ "id": "all-signups", "triggers": [{ "event": "sign*" }] }), |_| Ok(json!(1)));
    app.sync(&env).await;
    env.post("/events", json!([
        { "name": "signup", "data": { "user": "a", "plan": "free" } },
        { "name": "signup", "data": { "user": "a", "plan": "pro" } },
        { "name": "signup", "data": { "user": "b", "plan": "pro" } },
    ]))
    .await;
    for _ in 0..4 {
        env.post("/events", json!({ "name": "ping" })).await;
    }
    // Event-level dedup by id.
    env.post("/events", json!({ "name": "ping", "id": "same" })).await;
    let dup = env.post("/events", json!({ "name": "ping", "id": "same" })).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(env.runs("welcome").await.len(), 2, "one per user");
    assert_eq!(env.runs("limited").await.len(), 2, "rate limited to 2");
    assert_eq!(env.runs("vip").await.len(), 2, "only pro signups");
    assert_eq!(env.runs("all-signups").await.len(), 3, "wildcard trigger");
    assert_eq!(env.get("/events?name=ping").await["items"].as_array().unwrap().len(), 5, "the duplicate isn't stored");
    assert!(dup["ids"][0].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn singleton_skip_and_cancel() {
    let env = env().await;
    let app = MockApp::start("single").await;
    app.function(json!({ "id": "skip", "singleton": { "mode": "skip" }, "triggers": [{ "event": "s" }] }), |ctx| {
        ctx.sleep("hold", 400)?;
        Ok(json!(ctx.event["data"]["n"]))
    });
    app.function(json!({ "id": "replace", "singleton": { "mode": "cancel", "key": "event.data.k" }, "triggers": [{ "event": "s" }] }), |ctx| {
        ctx.sleep("hold", 400)?;
        Ok(json!(ctx.event["data"]["n"]))
    });
    app.sync(&env).await;
    env.post("/events", json!({ "name": "s", "data": { "n": 1, "k": "x" } })).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    env.post("/events", json!({ "name": "s", "data": { "n": 2, "k": "x" } })).await;
    eventually(5000, "runs to finish", || async {
        env.runs("skip").await.iter().all(|r| r["status"] != "waiting" && r["status"] != "running" && r["status"] != "queued")
            && env.runs("replace").await.iter().all(|r| ["completed", "canceled"].contains(&r["status"].as_str().unwrap()))
    })
    .await;
    let skip = env.runs("skip").await;
    assert_eq!(skip.iter().filter(|r| r["status"] == "completed").count(), 1);
    assert_eq!(skip.iter().find(|r| r["status"] == "completed").unwrap()["output"], 1);
    let replace = env.runs("replace").await;
    let done: Vec<_> = replace.iter().filter(|r| r["status"] == "completed").collect();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["output"], 2, "the newer run wins");
}

/// A start that can't be made, because a key of its is too much, leaves the run alone that it would have replaced.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_fails_cancels_nothing() {
    let env = env().await;
    let app = MockApp::start("replaced").await;
    let much = vec!["event.data.s"; 250].join(" + ");
    for (id, flow) in [("by-concurrency", json!({ "concurrency": [{ "limit": 9, "key": much }] })), ("by-throttle", json!({ "throttle": { "limit": 9, "period_ms": 1000, "key": much } }))] {
        let mut def = json!({ "id": id, "singleton": { "mode": "cancel" }, "triggers": [{ "event": "never" }] });
        def.as_object_mut().unwrap().extend(flow.as_object().unwrap().clone());
        app.function(def, |ctx| {
            ctx.sleep("hold", 800)?;
            Ok(ctx.event["data"]["s"].clone())
        });
    }
    app.sync(&env).await;
    for id in ["by-concurrency", "by-throttle"] {
        let path = format!("/functions/{id}/invoke");
        env.post(&path, json!({ "data": { "s": "first" } })).await;
        eventually(3000, "the first run to go on", || async { env.runs(id).await.iter().any(|r| r["status"] == "waiting") }).await;
        let (status, answer) = env.call(Method::POST, &path, Some(json!({ "data": { "s": "a".repeat(900_000) } }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        eventually(5000, "the first run to end", || async { env.runs(id).await.iter().any(|r| r["status"] == "completed") }).await;
        let runs = env.runs(id).await;
        assert!(runs.len() == 1 && runs[0]["output"] == "first", "{id}: {runs:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn throttle_delays_runs() {
    let env = env().await;
    let app = MockApp::start("throttle").await;
    app.function(json!({ "id": "slowly", "throttle": { "limit": 2, "period_ms": 1000 }, "triggers": [{ "event": "t" }] }), |_| Ok(json!(now_ms())));
    app.sync(&env).await;
    let start = now_ms();
    let events: Vec<Value> = (0..4).map(|_| json!({ "name": "t" })).collect();
    env.post("/events", json!(events)).await;
    eventually(6000, "all throttled runs", || async {
        env.runs("slowly").await.iter().filter(|r| r["status"] == "completed").count() == 4
    })
    .await;
    let last = env.runs("slowly").await.iter().map(|r| r["output"].as_i64().unwrap()).max().unwrap();
    assert!(last - start >= 900, "4 runs at 2/s finished after {}ms", last - start);
}

#[tokio::test(flavor = "multi_thread")]
async fn cron_triggers_and_timeouts() {
    let env = env().await;
    let app = MockApp::start("cron").await;
    app.function(json!({ "id": "every-second", "triggers": [{ "cron": "* * * * * *" }] }), |ctx| Ok(ctx.event["name"].clone()));
    app.function(json!({ "id": "starts-paused", "paused": true, "triggers": [] }), |_| Ok(json!(1)));
    app.function(json!({ "id": "slow-run", "timeouts": { "finish_ms": 500 }, "triggers": [{ "event": "slow" }] }), |ctx| {
        ctx.sleep("forever", 60_000)?;
        Ok(json!(1))
    });
    app.sync(&env).await;
    let s = env.get("/schedules/fn-every-second-0").await;
    assert_eq!(s["target"]["function_id"], "every-second");
    eventually(4000, "a cron run", || async { env.runs("every-second").await.iter().any(|r| r["status"] == "completed") }).await;
    let r = env.runs("every-second").await.into_iter().find(|r| r["status"] == "completed").unwrap();
    assert_eq!(r["output"], "roll/scheduled.timer");

    env.post("/events", json!({ "name": "slow" })).await;
    eventually(5000, "the run to time out", || async { env.runs("slow-run").await.first().is_some_and(|r| r["status"] == "canceled") }).await;
    assert_eq!(env.runs("slow-run").await[0]["error"]["name"], "FinishTimeout");

    let (s, v) = env.call(Method::POST, "/schedules", Some(json!({ "id": "fn-every-second-1", "cron": "@yearly", "function": "every-second" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a sync would take it for its own: {v}");

    // Pausing a function pauses its cron and its queue, and a deploy's sync leaves it paused.
    env.post("/functions/every-second/pause", json!({})).await;
    app.sync(&env).await;
    assert_eq!((&env.get("/functions/every-second").await["paused"], &env.get("/schedules/fn-every-second-0").await["paused"]), (&json!(true), &json!(true)));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let n = env.runs("every-second").await.len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(env.runs("every-second").await.len(), n);
    let r = env.post("/functions/every-second/invoke", json!({})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(env.get(&format!("/runs/{}", run_id(&r))).await["status"], "queued", "paused functions queue runs");
    env.post("/functions/every-second/resume", json!({})).await;
    env.wait_run(&run_id(&r), 3000).await;
    // Nor does a sync pause again what the code says is paused, once somebody has resumed it.
    let paused = async || env.get("/functions/starts-paused").await["paused"].clone();
    assert_eq!(paused().await, true);
    env.post("/functions/starts-paused/resume", json!({})).await;
    app.sync(&env).await;
    assert_eq!(paused().await, false);

    // Removing the trigger removes the schedule.
    let app2 = MockApp::start("cron").await;
    app2.function(json!({ "id": "every-second", "triggers": [] }), |_| Ok(json!(1)));
    app2.sync(&env).await;
    let (s, _) = env.call(Method::GET, "/schedules/fn-every-second-0", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_api_rerun_wait_and_apps() {
    let env = env().await;
    let app = MockApp::start("api").await;
    app.function(json!({ "id": "echo", "triggers": [] }), |ctx| Ok(ctx.event["data"].clone()));
    app.sync(&env).await;
    let r = env.post("/functions/echo/invoke", json!({ "data": { "x": 1 }, "wait": "5s" })).await;
    assert_eq!(r["output"], json!({ "x": 1 }));
    let again = env.post(&format!("/runs/{}/rerun", r["id"].as_str().unwrap()), json!({})).await;
    assert_ne!(again["id"], r["id"]);
    let waited = env.get(&format!("/runs/{}/wait?timeout=5s", again["id"].as_str().unwrap())).await;
    assert_eq!(waited["output"], json!({ "x": 1 }));
    // Invoke with a dedup id returns the same run.
    let a = env.post("/functions/echo/invoke", json!({ "data": 1, "id": "once" })).await;
    let b = env.post("/functions/echo/invoke", json!({ "data": 2, "id": "once" })).await;
    assert_eq!(a["run_id"], b["run_id"]);

    let f = env.get("/functions/echo").await;
    assert_eq!(f["app_id"], "api");
    assert_eq!(env.get("/functions").await.as_array().unwrap().len(), 1);
    eventually(5000, "three completed runs", || async {
        env.get("/runs?function=echo&status=completed").await["items"].as_array().unwrap().len() == 3
    })
    .await;
    let (s, _) = env.call(Method::POST, "/functions/missing/invoke", Some(json!({}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Another app can't take over a function id.
    let other = MockApp::start("thief").await;
    other.function(json!({ "id": "echo", "triggers": [] }), |_| Ok(json!(0)));
    let (s, _) = env.call(Method::POST, "/apps", Some(json!({ "url": other.url }))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // Bad definitions are rejected.
    let bad = MockApp::start("bad").await;
    bad.function(json!({ "id": "x", "triggers": [{ "event": "e", "if": "event.data ==" }] }), |_| Ok(json!(0)));
    let (s, _) = env.call(Method::POST, "/apps", Some(json!({ "url": bad.url }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Apps can also push their definitions.
    let pushed = env.post("/apps", json!({ "id": "pushed", "url": app.url, "functions": [{ "id": "pushed-fn", "triggers": [{ "event": "p" }] }] })).await;
    assert_eq!(pushed["id"], "pushed");
    assert_eq!(env.get("/apps").await.as_array().unwrap().len(), 2);

    let (s, _) = env.delete("/apps/api").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = env.call(Method::GET, "/functions/echo", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// A failed run goes on from the step it failed at, once, and its function says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_goes_on_from_where_it_stopped() {
    let env = env().await;
    let app = MockApp::start("resume").await;
    let down = Arc::new(AtomicBool::new(true));
    let broken = down.clone();
    app.function(json!({ "id": "order", "retries": 1, "triggers": [] }), move |ctx| {
        let app = ctx.event["data"]["n"].clone();
        if ctx.memo("charge").is_none() {
            ctx.effect("charged");
        }
        ctx.run("charge", || Ok(json!("paid")))?;
        // An error the function lives with isn't what it stopped at.
        if ctx.memo("coupon").is_none() {
            ctx.effect("coupon");
        }
        let _ = ctx.try_run("coupon", || Err("no such coupon".into()))?;
        ctx.run("note", || Ok(json!("noted")))?;
        ctx.run("ship", || if broken.load(SeqCst) { Err("no driver".into()) } else { Ok(app) })
    });
    app.sync(&env).await;
    let first = env.post("/functions/order/invoke", json!({ "data": { "n": 7 }, "wait": "8s" })).await;
    assert_eq!(first["status"], "failed", "{first}");
    let stopped = json!({ "at": "step", "id": "ship", "tries": 2 });
    assert_eq!(first["stopped"], stopped);
    let last = env.get("/functions").await[0]["last"].clone();
    assert_eq!(last, json!({ "id": first["id"], "status": "failed", "at": first["ended_at"], "stopped": stopped }));

    // One that failed before roll noted where goes on just the same.
    let mut before = env.store.run_get(first["id"].as_str().unwrap()).await.unwrap().unwrap();
    before.stopped = None;
    assert!(env.store.run_put(&before, tasks::store::Expect::Version(before.version)).await.unwrap());

    down.store(false, SeqCst);
    let path = format!("/runs/{}/retry", first["id"].as_str().unwrap());
    let on = env.post(&path, json!({})).await;
    assert_eq!(on["retry_of"], first["id"]);
    let on = env.wait_run(on["id"].as_str().unwrap(), 8000).await;
    assert_eq!((&on["status"], &on["output"]), (&json!("completed"), &json!(7)), "{on}");
    assert_eq!(app.effects("charged"), 1, "what was done isn't done twice");
    assert_eq!(app.effects("coupon"), 2, "tried twice in the first run, and not again");
    let kept = |run: &Value| run["steps"].as_array().unwrap().iter().filter(|s| s["kept"] == true).map(|s| s["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(kept(&on), ["charge", "coupon", "note"]);
    assert_eq!(env.get("/functions/order").await["last"]["status"], "completed");
    assert_eq!(env.get(&format!("/runs/{}", first["id"].as_str().unwrap())).await["replaced_by"], on["id"]);
    // Asked twice, or of one that finished, it says so and starts nothing.
    for path in [path, format!("/runs/{}/retry", on["id"].as_str().unwrap())] {
        assert_eq!(env.call(Method::POST, &path, Some(json!({}))).await.0, StatusCode::CONFLICT, "{path}");
    }
    assert_eq!(env.runs("order").await.len(), 2);

    // All of a function at once, without those that went on already.
    down.store(true, SeqCst);
    for n in 0..3 {
        let r = env.post("/functions/order/invoke", json!({ "data": { "n": n }, "wait": "8s" })).await;
        assert_eq!(r["status"], "failed", "{r}");
    }
    down.store(false, SeqCst);
    for (body, went, more) in [(json!({ "limit": 2 }), 2, true), (json!({}), 1, false)] {
        let r = env.post("/functions/order/retry", body).await;
        assert_eq!((&r["retried"], &r["more"], r["runs"].as_array().unwrap().len()), (&json!(went), &json!(more), went), "{r}");
        assert!(env.get(&format!("/runs/{}", r["runs"][0].as_str().unwrap())).await["retry_of"].is_string());
    }
    eventually(8000, "all of them to finish", || async { env.runs("order").await.iter().filter(|r| r["status"] == "completed").count() == 4 }).await;
    assert_eq!(app.effects("charged"), 4);
}

/// What a failed run had invoked goes on with it: nothing it did is done twice, and a run somebody
/// went on with by hand is waited for, or its result taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_goes_on_with_what_it_invoked() {
    let env = env().await;
    let app = MockApp::start("shop").await;
    let (down, slow) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
    let (broken, takes) = (down.clone(), slow.clone());
    app.function(json!({ "id": "pay", "retries": 0, "triggers": [] }), move |ctx| {
        if ctx.memo("charge").is_none() {
            ctx.effect("charged");
        }
        ctx.run("charge", || Ok(json!("paid")))?;
        ctx.run("receipt", || {
            if takes.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(800));
            }
            if broken.load(SeqCst) { Err("no printer".into()) } else { Ok(json!("receipt")) }
        })
    });
    app.function(json!({ "id": "order", "retries": 0, "triggers": [] }), |ctx| match ctx.invoke("pay", "pay", json!(1), None)? {
        Ok(v) => Ok(v),
        Err(error) => Err(Stop::Step { id: "pay".into(), error }),
    });
    app.sync(&env).await;
    let fail = async || {
        down.store(true, SeqCst);
        let r = env.post("/functions/order/invoke", json!({ "wait": "8s" })).await;
        assert_eq!((&r["status"], &r["stopped"]["id"]), (&json!("failed"), &json!("pay")), "{r}");
        down.store(false, SeqCst);
        r["id"].as_str().unwrap().to_string()
    };
    let done = async |id: &Value| {
        let r = env.wait_run(id.as_str().unwrap(), 8000).await;
        assert_eq!((&r["status"], &r["output"]), (&json!("completed"), &json!("receipt")), "{r}");
    };

    let on = env.post(&format!("/runs/{}/retry", fail().await), json!({})).await;
    done(&on["id"]).await;
    assert_eq!((app.effects("charged"), env.runs("pay").await.len()), (1, 2));

    // Went on with by hand: while that works, the run that invoked it says so.
    let order = fail().await;
    let pay = env.runs("pay").await.into_iter().find(|r| r["status"] == "failed" && r["replaced_by"].is_null()).unwrap();
    slow.store(true, SeqCst);
    let by_hand = env.post(&format!("/runs/{}/retry", pay["id"].as_str().unwrap()), json!({})).await;
    let (s, v) = env.call(Method::POST, &format!("/runs/{order}/retry"), None).await;
    assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains(by_hand["id"].as_str().unwrap()), "{s} {v}");
    done(&by_hand["id"]).await;
    let on = env.post(&format!("/runs/{order}/retry"), json!({})).await;
    done(&on["id"]).await;
    assert_eq!((app.effects("charged"), env.runs("pay").await.len()), (2, 4), "its result is taken as it is");
}

/// Something in the way of an invoked run is that step's error alone: what was finished beside it is
/// kept, and going on again finds the same run.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_beside_an_invoke_that_cant_go_on_is_done_once() {
    let env = env().await;
    let app = MockApp::start("side").await;
    let down = Arc::new(AtomicBool::new(true));
    let (no_bank, no_card) = (down.clone(), down.clone());
    app.function(json!({ "id": "pay", "retries": 0, "singleton": { "mode": "skip" }, "triggers": [] }), move |ctx| {
        if ctx.memo("hold").is_none() {
            ctx.effect("held");
        }
        ctx.run("hold", || Ok(json!(1)))?;
        if ctx.event["data"] == "slow" {
            ctx.sleep("work", 60_000)?;
        }
        ctx.run("take", || if no_bank.load(SeqCst) { Err("down".into()) } else { Ok(json!("paid")) })
    });
    // Both at once, in one answer.
    app.function(json!({ "id": "order", "retries": 0, "triggers": [] }), move |ctx| {
        let mut ops = Vec::new();
        if ctx.memo("pay").is_none() {
            ops.push(json!({ "op": "invoke", "id": "pay", "function": "pay", "data": "order" }));
        }
        if ctx.memo("charge").is_none() {
            ops.push(if no_card.load(SeqCst) {
                json!({ "op": "run", "id": "charge", "error": { "name": "Error", "message": "down" } })
            } else {
                ctx.effect("charged");
                json!({ "op": "run", "id": "charge", "data": "done" })
            });
        }
        if !ops.is_empty() {
            return Err(Stop::Ops(ops));
        }
        for id in ["charge", "pay"] {
            if let Some(Err(error)) = ctx.memo(id) {
                return Err(Stop::Step { id: id.into(), error });
            }
        }
        Ok(json!("ok"))
    });
    app.sync(&env).await;
    let first = env.post("/functions/order/invoke", json!({ "wait": "8s" })).await;
    assert_eq!((&first["status"], &first["stopped"]["id"]), (&json!("failed"), &json!("charge")), "{first}");
    down.store(false, SeqCst);
    let again = async |run: &Value| {
        let on = env.post(&format!("/runs/{}/retry", run["id"].as_str().unwrap()), json!({})).await;
        env.wait_run(on["id"].as_str().unwrap(), 8000).await
    };

    // Another run of `pay` is working, and it runs one at a time.
    let live = env.post("/functions/pay/invoke", json!({ "data": "slow" })).await["run_id"].as_str().unwrap().to_string();
    let second = again(&first).await;
    assert_eq!((&second["status"], &second["stopped"]["id"]), (&json!("failed"), &json!("pay")), "{second}");
    assert!(second["error"]["message"].as_str().unwrap().contains(&live), "{second}");
    assert_eq!(app.effects("charged"), 1);

    env.post(&format!("/runs/{live}/cancel"), json!({})).await;
    let third = again(&second).await;
    assert_eq!((&third["status"], &third["output"]), (&json!("completed"), &json!("ok")), "{third}");
    assert_eq!((app.effects("charged"), app.effects("held")), (1, 2), "one of them is the other run's own");
}

/// An invoked run that ended while nobody heard it (a crash in between) is heard at the next call.
#[tokio::test(flavor = "multi_thread")]
async fn an_invoked_run_that_ended_unheard_is_heard_at_the_next_call() {
    let env = env().await;
    let app = MockApp::start("unheard").await;
    app.function(json!({ "id": "child", "triggers": [] }), |ctx| ctx.wait_for_event("never", "never", None, None, 60_000));
    app.function(json!({ "id": "parent", "triggers": [] }), |ctx| match (ctx.memo("child"), ctx.memo("nap")) {
        (Some(Ok(v)), _) => Ok(v),
        (_, nap) => {
            let mut ops = vec![json!({ "op": "invoke", "id": "child", "function": "child", "data": 1 })];
            if nap.is_none() {
                ops.push(json!({ "op": "sleep", "id": "nap", "duration_ms": 1500 }));
            }
            Err(Stop::Ops(ops))
        }
    });
    app.sync(&env).await;
    let parent = env.post("/functions/parent/invoke", json!({})).await["run_id"].as_str().unwrap().to_string();
    let waits = async |function: &str| env.runs(function).await.first().is_some_and(|r| r["status"] == "waiting");
    eventually(1400, "both to wait", || async { waits("parent").await && waits("child").await }).await;
    let id = env.runs("child").await[0]["id"].as_str().unwrap().to_string();
    let mut child = env.store.run_get(&id).await.unwrap().unwrap();
    (child.status, child.output, child.ended_at) = (tasks::model::RunStatus::Completed, Some(json!("made")), Some(now_ms()));
    child.pending.clear();
    assert!(env.store.run_put(&child, tasks::store::Expect::Version(child.version)).await.unwrap());
    let r = env.wait_run(&parent, 8000).await;
    assert_eq!((&r["status"], &r["output"]), (&json!("completed"), &json!("made")), "{r}");
}

/// A function that runs one at a time: what goes on never takes the place of a run that's working.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_goes_on_cancels_none_that_is_working() {
    let env = env().await;
    let app = MockApp::start("single").await;
    let down = Arc::new(AtomicBool::new(true));
    let broken = down.clone();
    app.function(json!({ "id": "one", "retries": 0, "singleton": { "mode": "cancel" }, "triggers": [] }), move |ctx| {
        ctx.run("work", || {
            if broken.load(SeqCst) {
                return Err("down".into());
            }
            std::thread::sleep(Duration::from_millis(600));
            Ok(json!(1))
        })
    });
    app.sync(&env).await;
    for _ in 0..2 {
        assert_eq!(env.post("/functions/one/invoke", json!({ "wait": "8s" })).await["status"], "failed");
    }
    down.store(false, SeqCst);
    let live = env.post("/functions/one/invoke", json!({})).await;
    let none = env.post("/functions/one/retry", json!({})).await;
    assert_eq!((&none["retried"], &none["more"]), (&json!(0), &json!(true)), "{none}");
    assert_eq!(env.wait_run(live["run_id"].as_str().unwrap(), 8000).await["status"], "completed");
    for more in [true, false] {
        let r = env.post("/functions/one/retry", json!({})).await;
        assert_eq!((&r["retried"], &r["more"]), (&json!(1), &json!(more)), "{r}");
        assert_eq!(env.wait_run(r["runs"][0].as_str().unwrap(), 8000).await["status"], "completed");
    }
}

/// Canceling doesn't stop the call that's under way: a run goes on only once that has answered, and
/// what it did counts as done.
#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_run_goes_on_once_its_app_has_answered() {
    let env = env().await;
    let app = MockApp::start("slow").await;
    app.function(json!({ "id": "slow", "triggers": [] }), |ctx| {
        if ctx.memo("charge").is_none() {
            ctx.effect("charged");
        }
        ctx.run("charge", || {
            std::thread::sleep(Duration::from_millis(800));
            Ok(json!("paid"))
        })
    });
    app.sync(&env).await;
    let id = env.post("/functions/slow/invoke", json!({})).await["run_id"].as_str().unwrap().to_string();
    eventually(8000, "the step to start", || async { app.effects("charged") == 1 }).await;
    env.post(&format!("/runs/{id}/cancel"), json!({})).await;
    let path = format!("/runs/{id}/retry");
    let (s, v) = env.call(Method::POST, &path, None).await;
    assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("hasn't answered yet"), "{s} {v}");
    let mut on = Value::Null;
    let until = now_ms() + 8000;
    while on.is_null() {
        assert!(now_ms() < until, "it never went on");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (s, v) = env.call(Method::POST, &path, None).await;
        if s.is_success() {
            on = v["id"].clone();
        }
    }
    let r = env.wait_run(on.as_str().unwrap(), 8000).await;
    assert_eq!((&r["status"], &r["output"], app.effects("charged")), (&json!("completed"), &json!("paid"), 1), "{r}");
}

/// An app that's down: the run says it's the app, and calls to it aren't counted as messages.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_says_when_its_app_is_down() {
    let env = env().await;
    let app = MockApp::start("gone").await;
    app.function(json!({ "id": "gone", "retries": 1, "triggers": [] }), |_| Ok(json!(1)));
    app.sync(&env).await;
    app.state.forget();
    let r = env.post("/functions/gone/invoke", json!({ "wait": "8s" })).await;
    assert_eq!((&r["status"], &r["stopped"]), (&json!("failed"), &json!({ "at": "app", "status": 404, "tries": 2 })), "{r}");
    let total = env.get("/usage?days=1").await["total"].clone();
    assert_eq!((&total["deliveries"], &total["failed_attempts"], &total["dead"]), (&json!(2), &json!(0), &json!(0)));
}

/// A function's name that another app has taken since: a run of the first app isn't started again
/// there, with what it was given.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_isnt_started_again_in_another_app() {
    let env = env().await;
    let first = MockApp::start("first").await;
    first.function(json!({ "id": "fails", "retries": 0, "triggers": [] }), |_| Err(Stop::Error { message: "kaput".into(), retriable: false }));
    first.sync(&env).await;
    let failed = env.post("/functions/fails/invoke", json!({ "data": "theirs", "wait": "5s" })).await["id"].as_str().unwrap().to_string();
    first.state.forget();
    first.sync(&env).await;
    let second = MockApp::start("second").await;
    second.function(json!({ "id": "fails", "triggers": [] }), |_| Ok(json!(1)));
    second.sync(&env).await;
    for again in ["retry", "rerun"] {
        let (s, v) = env.call(Method::POST, &format!("/runs/{failed}/{again}"), None).await;
        assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("(first)"), "{again}: {s} {v}");
    }
    let all = env.post("/functions/fails/retry", json!({})).await;
    assert_eq!((&all["retried"], second.calls("fails").len()), (&json!(0), 0), "{all}");
}

/// A run goes on in the app it began in. When that app no longer has the function and another one brings
/// the name, the run ends, and the other app gets nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_goes_on_only_in_the_app_it_began_in() {
    let env = env().await;
    let waits = |app: &MockApp| app.function(json!({ "id": "waits", "triggers": [] }), |ctx| ctx.wait_for_event("later", "later", None, None, 60_000));
    let first = MockApp::start("first").await;
    waits(&first);
    first.sync(&env).await;
    let run = run_id(&env.post("/functions/waits/invoke", json!({ "data": "MARK" })).await);
    eventually(5000, "a waiting run", || async { env.get(&format!("/runs/{run}")).await["status"] == "waiting" }).await;
    first.state.forget();
    first.sync(&env).await;
    let second = MockApp::start("second").await;
    waits(&second);
    second.sync(&env).await;
    env.post("/events", json!({ "name": "later", "data": "MARK" })).await;
    let ended = env.wait_run(&run, 5000).await;
    assert_eq!((ended["status"].as_str(), ended["error"]["name"].as_str(), second.calls("waits").len()), (Some("failed"), Some("FunctionNotFound"), 0), "{ended}");
}

/// Read again by its id: while its old address answers, a deploy moves it.
#[tokio::test(flavor = "multi_thread")]
async fn reading_an_app_again_never_puts_it_back() {
    let env = env().await;
    let new = MockApp::start("shop").await;
    new.function(json!({ "id": "new", "triggers": [] }), |_| Ok(json!(1)));
    let moves = Arc::new(AtomicBool::new(false));
    let (now, sync, url) = (moves.clone(), format!("{}/v1/tasks/apps", env.api), new.url.clone());
    let router = axum::Router::new().fallback(move || {
        let (now, sync, url) = (now.clone(), sync.clone(), url.clone());
        async move {
            if now.swap(false, SeqCst) {
                assert!(reqwest::Client::new().post(sync).json(&json!({ "url": url })).send().await.unwrap().status().is_success());
            }
            axum::Json(json!({ "id": "shop", "functions": [{ "id": "old", "triggers": [] }] }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let old = format!("http://{}/api/roll", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    env.post("/apps", json!({ "url": old })).await;
    moves.store(true, SeqCst);
    let app = env.post("/apps", json!({ "id": "shop" })).await;
    assert_eq!((app["url"].as_str(), app["functions"][0]["id"].as_str()), (Some(new.url.as_str()), Some("new")), "{app}");
    assert!(env.get("/functions").await.as_array().unwrap().iter().all(|f| f["id"] == "new"));

    // Whoever has it read again needn't know the rest of its address.
    env.post("/apps", json!({ "id": "off", "url": "http://ada:MARK@127.0.0.1:1/MARK?key=MARK", "functions": [] })).await;
    let (s, v) = env.call(Method::POST, "/apps", Some(json!({ "id": "off" }))).await;
    assert!(s == StatusCode::BAD_REQUEST && v["error"].as_str().unwrap().contains("http://127.0.0.1:1") && !v.to_string().contains("MARK"), "{s} {v}");
}

/// Starting a function with an id asks for the same start again, never for what somebody else sent
/// under that id.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_used_before_starts_nothing_else() {
    let env = env().await;
    let app = MockApp::start("app").await;
    for id in ["echo", "other"] {
        app.function(json!({ "id": id, "triggers": [] }), |ctx| Ok(ctx.event["data"].clone()));
    }
    app.sync(&env).await;
    env.post("/events", json!({ "name": "order.paid", "id": "order-7", "data": "MARK" })).await;
    let start = async |function: &str, body: Value| env.call(Method::POST, &format!("/functions/{function}/invoke"), Some(body)).await;
    let (s, v) = start("echo", json!({ "id": "order-7", "wait": "5s" })).await;
    assert!(s == StatusCode::CONFLICT && !v.to_string().contains("MARK"), "{s} {v}");
    let first = start("echo", json!({ "id": "mine", "data": 1 })).await.1;
    assert_eq!(start("echo", json!({ "id": "mine", "data": 1 })).await.1["run_id"], first["run_id"]);
    assert_eq!(start("other", json!({ "id": "mine", "data": 1 })).await.0, StatusCode::CONFLICT);
    env.wait_run(&run_id(&first), 5000).await;
    assert_eq!((app.calls("echo").len(), app.calls("other").len()), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn webhook_ingestion_and_events_api() {
    let env = env().await;
    let app = MockApp::start("hooks").await;
    app.function(json!({ "id": "stripe", "triggers": [{ "event": "stripe/charge.succeeded" }] }), |ctx| Ok(ctx.event["data"]["amount"].clone()));
    app.sync(&env).await;
    let resp = env
        .http
        .post(format!("{}/v1/tasks/e/stripe/charge.succeeded", env.api))
        .header("idempotency-key", "evt_1")
        .json(&json!({ "amount": 500 }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    env.http.post(format!("{}/v1/tasks/e/stripe/charge.succeeded", env.api)).header("idempotency-key", "evt_1").json(&json!({ "amount": 500 })).send().await.unwrap();
    eventually(5000, "the run", || async { env.runs("stripe").await.first().is_some_and(|r| r["status"] == "completed") }).await;
    assert_eq!(env.runs("stripe").await.len(), 1);
    assert_eq!(env.runs("stripe").await[0]["output"], 500);
    let events = env.get("/events?name=stripe/charge.succeeded").await;
    assert_eq!(events["items"].as_array().unwrap().len(), 1);
    let (s, _) = env.call(Method::POST, "/events", Some(json!({ "name": "" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workflows_survive_a_worker_crash() {
    let env = env().await;
    let mut b = env.node(|_| {}).await;
    let app = MockApp::start("durable").await;
    app.function(json!({ "id": "pipeline", "triggers": [{ "event": "p" }] }), |ctx| {
        let a = ctx.run("a", || {
            std::thread::sleep(Duration::from_millis(200));
            Ok(json!(1))
        })?;
        ctx.sleep("pause", 300)?;
        let b = ctx.run("b", || Ok(json!(2)))?;
        Ok(json!(a.as_i64().unwrap() + b.as_i64().unwrap()))
    });
    app.sync(&env).await;
    let events: Vec<Value> = (0..10).map(|i| json!({ "name": "p", "data": { "i": i } })).collect();
    env.post("/events", json!(events)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    b.worker.take().unwrap().kill();
    // As long as the runs move (a loaded machine may take long), wait; a run that stops moving
    // for several leases and backoffs is stuck.
    let (mut deadline, mut seen) = (now_ms() + 10_000, String::new());
    loop {
        let runs = env.runs("pipeline").await;
        if runs.iter().filter(|r| r["status"] == "completed").count() == 10 {
            break;
        }
        assert!(runs.iter().all(|r| r["status"] != "failed"), "pipeline failed: {runs:#?}");
        let now_at: String = runs.iter().map(|r| format!("{}@{} ", r["id"], r["version"])).collect();
        if now_at != seen {
            (deadline, seen) = (now_ms() + 10_000, now_at);
        }
        if now_ms() >= deadline {
            for run in &runs {
                if let Some(id) = run["invocation"].as_str() {
                    eprintln!("invocation {id}: {:#?}", env.message(id).await);
                }
            }
            panic!("pipelines did not recover: {runs:#?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(env.runs("pipeline").await.iter().all(|r| r["output"] == 3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sleep_timer_waits_for_pending_publication() {
    use tasks::model::{MsgState, PendingOp, RunStatus, Target, TimerKind};
    use tasks::store::Expect;

    let env = env().await;
    env.shutdown().await;
    let app = MockApp::start("timer-handoff").await;
    app.function(json!({ "id": "timer-handoff" }), |_| Ok(json!(3)));
    app.sync(&env).await;
    let reply = env.post("/functions/timer-handoff/invoke", json!({ "data": {} })).await;
    let id = run_id(&reply);
    let mut run = env.store.run_get(&id).await.unwrap().unwrap();
    let mut invocation = env.store.msg_get(run.invocation.as_ref().unwrap()).await.unwrap().unwrap();
    invocation.state = MsgState::Active;
    invocation.due_at = now_ms() + 60_000;
    assert!(env.store.msg_update(&invocation, invocation.version).await.unwrap());

    let mut timer = invocation.clone();
    timer.id = tasks::ids::new_id("msg");
    timer.target = Target::Timer { run_id: id.clone(), step_id: "pause".into(), kind: TimerKind::Sleep };
    timer.state = MsgState::Pending;
    timer.due_at = now_ms();
    timer.attempts = 0;
    env.store.msg_insert(&timer, b"").await.unwrap();
    let mut worker = env.node(|_| {}).await;
    eventually(5000, "the early sleep timer to be polled", || async {
        let m = env.store.msg_get(&timer.id).await.unwrap().unwrap();
        m.deferrals > 0 || m.state.is_final()
    }).await;
    let held = env.store.msg_get(&timer.id).await.unwrap().unwrap();
    assert_eq!(held.state, MsgState::Pending, "an early timer must survive pending publication");
    assert_eq!(held.attempts, 0);

    run.pending.push(PendingOp { step_id: "pause".into(), op: "sleep".into(), until: Some(timer.due_at), target: None, key: None, child_run: None });
    run.invocation = None;
    run.status = RunStatus::Waiting;
    assert!(env.store.run_put(&run, Expect::Version(run.version)).await.unwrap());
    let finished = env.wait_run(&id, 5000).await;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["output"], 3);
    assert!(env.store.steps(&id).await.unwrap().iter().any(|s| s.id == "pause"));
    worker.worker.take().unwrap().shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_invocation_waits_for_the_run_pointer() {
    use tasks::model::MsgState;
    use tasks::store::Expect;

    let env = env().await;
    env.shutdown().await;
    let app = MockApp::start("handoff").await;
    app.function(json!({ "id": "handoff" }), |_| Ok(json!(3)));
    app.sync(&env).await;
    let reply = env.post("/functions/handoff/invoke", json!({ "data": {} })).await;
    let id = run_id(&reply);
    let mut run = env.store.run_get(&id).await.unwrap().unwrap();
    let mut previous = env.store.msg_get(run.invocation.as_ref().unwrap()).await.unwrap().unwrap();
    previous.state = MsgState::Active;
    previous.due_at = now_ms() + 60_000;
    assert!(env.store.msg_update(&previous, previous.version).await.unwrap());

    // apply_ops enqueues its successor before publishing the successor's id in the run.
    let mut next = previous.clone();
    next.id = tasks::ids::new_id("msg");
    next.state = MsgState::Pending;
    next.due_at = now_ms();
    next.attempts = 0;
    env.store.msg_insert(&next, b"").await.unwrap();
    let mut worker = env.node(|_| {}).await;
    eventually(5000, "the successor to be polled", || async {
        let m = env.store.msg_get(&next.id).await.unwrap().unwrap();
        m.deferrals > 0 || m.state.is_final()
    }).await;
    let held = env.store.msg_get(&next.id).await.unwrap().unwrap();
    assert_eq!(held.state, MsgState::Pending, "the successor must survive the publication gap");
    assert_eq!(held.attempts, 0, "waiting does not consume a delivery attempt");
    assert!(env.store.attempts(&next.id).await.unwrap().is_empty());
    assert!(app.calls("handoff").is_empty(), "only the published invocation may run");

    run.invocation = Some(next.id.clone());
    assert!(env.store.run_put(&run, Expect::Version(run.version)).await.unwrap());
    let finished = env.wait_run(&id, 5000).await;
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["output"], 3);
    worker.worker.take().unwrap().shutdown().await;
}

/// Production and a copy of it name the same app. A person who brings the copy is told where the app
/// is and what would go, and nothing changes until they say it moves. A deploy isn't asked: that's how
/// an app that moved says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_asked_before_an_app_moves() {
    let env = env().await;
    let fine = |app: &MockApp, triggers: Value| app.function(json!({ "id": "report", "triggers": triggers }), |_| Ok(json!(1)));
    let (production, copy) = (MockApp::start("shop").await, MockApp::start("shop").await);
    fine(&production, json!([{ "cron": "@daily" }, { "cron": "@hourly" }]));
    production.function(json!({ "id": "cleanup", "triggers": [{ "cron": "@weekly", "tz": "Europe/Vienna" }] }), |_| Ok(json!(1)));
    fine(&copy, json!([{ "cron": "@hourly" }]));
    production.sync(&env).await;
    let with = async |kind: roll_auth::GrantKind, may: Vec<roll_auth::scope::Action>| {
        let grant = roll_auth::Grant { id: "ses_1".into(), name: "ada".into(), kind, scope: Default::default(), user: Some("usr_ada".into()), ask_otherwise: false, consented: false };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}/v1/tasks/apps", listener.local_addr().unwrap());
        let router = tasks::api::router(env.tasks.clone()).layer(axum::Extension(grant)).layer(axum::Extension(roll_auth::Capable(may)));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        at
    };
    let session = with(roll_auth::GrantKind::Session, vec![roll_auth::scope::Action::Read]).await;
    let token = with(roll_auth::GrantKind::Token, vec![]).await;
    let sends = async |at: &str, body: Value| {
        let r = env.http.post(at).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json::<Value>().await.unwrap())
    };
    let brings = async |body: Value| sends(&session, body).await;
    let host = |app: &MockApp| app.url.trim_end_matches("/api/roll").to_string();
    let (s, v) = brings(json!({ "url": copy.url })).await;
    assert_eq!((s, v["code"].as_str(), v["id"].as_str()), (409, Some("app_elsewhere"), Some("shop")), "{v}");
    assert_eq!((v["from"].as_str(), v["to"].as_str()), (Some(host(&production).as_str()), Some(host(&copy).as_str())), "{v}");
    assert_eq!((&v["functions"], &v["schedules"]), (&json!(["cleanup"]), &json!([{ "function": "report", "cron": "@daily" }, { "function": "cleanup", "cron": "@weekly", "tz": "Europe/Vienna" }])), "{v}");
    let there = async || (env.get("/apps").await[0]["url"].as_str().unwrap().trim_end_matches("/api/roll").to_string(), env.get("/schedules").await.as_array().unwrap().len());
    assert_eq!(there().await, (host(&production), 3));
    assert_eq!(brings(json!({ "url": production.url })).await.0, 200, "where it is already");
    assert_eq!(brings(json!({ "url": copy.url, "move": true })).await.0, 200);
    assert_eq!(there().await, (host(&copy), 1));
    let (s, _) = env.call(Method::POST, "/apps", Some(json!({ "url": production.url, "move": false }))).await;
    assert_eq!((s, there().await.0), (StatusCode::CONFLICT, host(&copy)), "whoever says they want to be asked");
    production.sync(&env).await;
    assert_eq!(there().await, (host(&production), 3), "a deploy's");
    // Somebody's own token in their CI is a deploy too. One that may not read isn't told what's there.
    let (s, v) = sends(&token, json!({ "url": copy.url, "move": false })).await;
    assert_eq!((s, &v["functions"], &v["schedules"]), (409, &json!([]), &json!([])), "{v}");
    let (s, v) = sends(&token, json!({ "url": copy.url })).await;
    assert_eq!((s, v["moved_from"].as_str(), there().await), (200, Some(host(&production).as_str()), (host(&copy), 1)), "whoever isn't asked is told");
    assert!(sends(&token, json!({ "url": copy.url })).await.1.get("moved_from").is_none());
}
