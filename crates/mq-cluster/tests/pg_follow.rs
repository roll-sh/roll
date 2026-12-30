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
    // (One of its own: an earlier run may have left its row.)
    let key = &format!("v\u{1f}claim-{:x}", mq_core::rand_u64());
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

/// A queue's row takes its bindings' rows with it, nobody else's, and followers hear of each.
#[tokio::test]
async fn a_queue_goes_with_its_bindings() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let m = PgMeta::connect(&url).await.unwrap();
    let (vhost, row) = (format!("v{:x}", mq_core::rand_u64()), serde_json::json!({}));
    let key = |parts: &[&str]| parts.iter().fold(vhost.clone(), |k, p| format!("{k}\u{1f}{p}"));
    let mine = [key(&["x", "q", "jobs", "a", "{}"]), key(&["y", "q", "jobs", "", "{}"])];
    let others = [key(&["x", "q", "jobs2", "a", "{}"]), key(&["x", "e", "jobs", "a", "{}"])];
    for k in mine.iter().chain(&others) {
        m.put("binding", k, &row).await.unwrap();
    }
    let at = m.put("queue", &key(&["jobs"]), &row).await.unwrap();
    assert!(!m.delete_queue(&vhost, "jobs", at - 1).await.unwrap());
    let (_, from) = m.changes_since(i64::MAX).await.unwrap();
    assert!(m.delete_queue(&vhost, "jobs", at).await.unwrap());
    let left: Vec<String> = m.list_vhost("binding", &vhost).await.unwrap().into_iter().map(|(k, _)| k).collect();
    assert_eq!(left.len(), 2);
    assert!(others.iter().all(|k| left.contains(k)) && m.get("queue", &key(&["jobs"])).await.unwrap().is_none());
    let (changes, _) = m.changes_since(from).await.unwrap();
    let gone: Vec<_> = changes.iter().filter(|c| c.value.is_none() && c.key.starts_with(&vhost)).map(|c| c.key.clone()).collect();
    assert_eq!(gone, [&mine[..], &[key(&["jobs"])]].concat());
    // The next write goes on from there.
    assert!(m.put("queue", &key(&["next"]), &row).await.unwrap() > changes.last().unwrap().version);
}

/// What several rows said, asked for at once, is what each says by itself.
#[tokio::test]
async fn rows_are_asked_for_together() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let m = PgMeta::connect(&url).await.unwrap();
    let vhost = format!("v{:x}", mq_core::rand_u64());
    let keys: Vec<String> = ["a", "b", "c", "never"].iter().map(|n| format!("{vhost}\u{1f}{n}")).collect();
    for round in 0..3 {
        for k in &keys[..3] {
            m.put("queue", k, &serde_json::json!({ "round": round, "of": k })).await.unwrap();
        }
    }
    m.delete("queue", &keys[1]).await.unwrap();
    // (Another kind of the same name isn't meant.)
    m.put("exchange", &keys[0], &serde_json::json!({})).await.unwrap();
    let all = m.histories("queue", &keys[1..]).await.unwrap();
    assert!(!all.contains_key(&keys[0]));
    for (k, len) in keys[1..].iter().zip([4, 3, 0]) {
        let said = all.get(k).cloned().unwrap_or_default();
        assert_eq!((said.len(), &said), (len, &m.history("queue", k).await.unwrap()));
    }
}
