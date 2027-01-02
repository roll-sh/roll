//! A definition whose `reconnect-delay` is longer than a duration can be: its link says so, and the others run.

mod common;

use common::*;
use serde_json::{Value, json};

fn shovel(delay: Value) -> Value {
    json!({ "src-uri": "amqp://", "src-queue": "q", "dest-uri": "amqp://", "dest-queue": "r", "reconnect-delay": delay })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delay_that_is_too_long_is_said_and_the_others_run() {
    let a = Node::start("a").await;
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "long", shovel(json!(1e300))).await.unwrap();
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "other", shovel(json!(1))).await.unwrap();
    let both = async |a: &Node| {
        let of = |name: &str| a.shovels.status().into_iter().find(|s| s["name"] == name).unwrap_or_default();
        until(10, "the other runs", async || of("other")["state"] == "running").await;
        assert!(of("long")["reason"].as_str().is_some_and(|r| r.contains("reconnect-delay")), "{}", of("long"));
    };
    both(&a).await;
    // And when the node starts again.
    both(&a.restart().await).await;
}
