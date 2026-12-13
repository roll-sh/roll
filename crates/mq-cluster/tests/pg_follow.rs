//! Followers on Postgres learn of a write from its notification, not from polling the version row.
//! Needs a Postgres URL in `ROLL_CODE_TEST_DATABASE` (`pnpm test:code --docker` sets one); skips without.

use mq_cluster::PgMeta;
use mq_core::meta::MetaStore;
use std::time::Duration;

#[tokio::test]
async fn a_write_wakes_the_other_nodes_follower() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let writer = PgMeta::connect(&url).await.unwrap();
    let follower = PgMeta::connect(&url).await.unwrap();
    let mut changed = follower.changed().expect("Postgres says when something changed");
    let (_, from) = follower.changes_since(i64::MAX).await.unwrap();
    writer.put("exchange", "v\u{1f}follow-test", &serde_json::json!({ "type": "direct" })).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), changed.changed()).await.expect("notified within 5 s").unwrap();
    let (changes, _) = follower.changes_since(from).await.unwrap();
    assert!(changes.iter().any(|c| c.key == "v\u{1f}follow-test"));
    writer.delete("exchange", "v\u{1f}follow-test").await.unwrap();
}
