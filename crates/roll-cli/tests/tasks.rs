//! `roll tasks` against roll tasks itself (its engine, worker and API) and the app of its own tests:
//! what somebody types at night when a function failed.
#![cfg(not(windows))]

#[allow(unexpected_cfgs)]
#[path = "../../tasks/tests/common/mod.rs"]
mod common;

use common::MockApp;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// `roll tasks runs retry` goes on from the failed step and `rerun` starts over; `functions retry`
/// goes on with every failed run of a function.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_is_continued_and_started_over() {
    let env = common::env().await;
    let app = MockApp::start("night").await;
    let down = Arc::new(AtomicBool::new(true));
    let broken = down.clone();
    app.function(json!({ "id": "order", "retries": 0, "triggers": [] }), move |ctx| {
        if ctx.memo("charge").is_none() {
            ctx.effect("charged");
        }
        ctx.run("charge", || Ok(json!("paid")))?;
        ctx.run("ship", || if broken.load(SeqCst) { Err("no driver".into()) } else { Ok(json!("shipped")) })
    });
    app.sync(&env).await;

    let home = tempfile::tempdir().unwrap();
    let roll = async |args: &[&str]| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.env("ROLL_API_URL", &env.api).env("HOME", home.path()).env("ROLL_TOKEN", "none").env_remove("ROLL_TASKS_URL").env_remove("ROLL_TASKS_TOKEN");
        let o = c.arg("tasks").args(args).output().await.unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    let ok = async |args: &[&str]| {
        let (ok, out) = roll(args).await;
        assert!(ok, "roll tasks {args:?}: {out}");
        out
    };
    let run = async |args: &[&str]| -> Value {
        let out = ok(&[args, &["--json"]].concat()).await;
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("roll tasks {args:?}: {out}"))
    };
    let ended = async |id: &str| run(&["runs", "wait", id, "--timeout", "8s"]).await["status"].as_str().unwrap().to_string();
    let fail = async || {
        let r = env.post("/functions/order/invoke", json!({ "wait": "8s" })).await;
        assert_eq!(r["status"], "failed", "{r}");
        r["id"].as_str().unwrap().to_string()
    };

    let first = fail().await;
    let shown = ok(&["runs", "show", &first]).await;
    assert!(shown.contains("stopped at step ship"), "{shown}");
    for address in [env.api.clone(), format!("{}/v1/tasks", env.api)] {
        let shown = ok(&["runs", "show", &first, "--tasks-url", &address]).await;
        assert!(shown.contains("stopped at step ship"), "{address}: {shown}");
    }

    down.store(false, SeqCst);
    let on = run(&["runs", "retry", &first]).await["id"].as_str().unwrap().to_string();
    assert_eq!((ended(&on).await.as_str(), app.effects("charged")), ("completed", 1), "what's done isn't done again");
    assert!(ok(&["runs", "show", &on]).await.contains("kept from the earlier run"));
    let (went, says) = roll(&["runs", "retry", &first]).await;
    assert!(!went && says.contains(&on), "it says which run went on already: {says}");

    let again = run(&["runs", "rerun", &first]).await["id"].as_str().unwrap().to_string();
    assert_eq!((ended(&again).await.as_str(), app.effects("charged")), ("completed", 2), "from its first step");

    down.store(true, SeqCst);
    let failed = [fail().await, fail().await];
    down.store(false, SeqCst);
    let all = run(&["functions", "retry", "order"]).await;
    let went = all["runs"].as_array().unwrap();
    assert_eq!(went.len(), failed.len(), "{all}");
    for id in went {
        assert_eq!(ended(id.as_str().unwrap()).await, "completed");
    }
    assert_eq!(app.effects("charged"), 4);
}
