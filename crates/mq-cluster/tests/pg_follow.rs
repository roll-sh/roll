//! The metadata on Postgres: followers learn of a write from its notification, not from polling the
//! version row, and a new row has one owner.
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

/// Two nodes claim the same new row, and neither has written when the other looks: one gets it.
#[tokio::test]
async fn a_new_row_has_one_owner() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let (a, b) = (PgMeta::connect(&url).await.unwrap(), PgMeta::connect(&url).await.unwrap());
    let (turns, conn) = url.parse::<tokio_postgres::Config>().unwrap().connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let key = "v\u{1f}claim-test";
    let (one, two) = (serde_json::json!({ "by": "a" }), serde_json::json!({ "by": "b" }));
    for _ in 0..5 {
        // Both are on their way before either can write.
        turns.batch_execute("BEGIN; UPDATE mq.mq_meta_version SET version = version WHERE id = 1").await.unwrap();
        let both = async { tokio::join!(a.cas("queue", key, None, &one), b.cas("queue", key, None, &two)) };
        let go = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            turns.batch_execute("COMMIT").await.unwrap();
        };
        let ((first, second), ()) = tokio::join!(both, go);
        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(first.is_some() != second.is_some(), "{first:?} {second:?}");
        let (row, version) = a.get_versioned("queue", key).await.unwrap().unwrap();
        assert_eq!((&row, Some(version)), if first.is_some() { (&one, first) } else { (&two, second) });
        // And a row that has changed since isn't written over.
        assert!(b.cas("queue", key, Some(version - 1), &two).await.unwrap().is_none());
        assert!(b.cas("queue", key, Some(version), &two).await.unwrap().is_some());
        a.delete("queue", key).await.unwrap();
    }
}
