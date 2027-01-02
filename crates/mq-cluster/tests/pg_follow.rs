//! The metadata on Postgres: followers learn of a write from its notification, not from polling the
//! version row, and a new row has one owner.
//! Needs a Postgres URL in `ROLL_CODE_TEST_DATABASE` (`pnpm test:queues` sets one); skips without.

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

/// A queue's row takes its bindings' rows with it, nobody else's, and followers hear of each. Also with names that have the keys'
/// separator in them.
#[tokio::test]
async fn a_queue_goes_with_its_bindings() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let vhost = format!("v{:x}", mq_core::rand_u64());
    goes_with_its_bindings(&url, &vhost, "jobs").await;
    goes_with_its_bindings(&url, &format!("{vhost}\u{1f}x"), "jobs\u{1f}\u{1e}").await;
}

async fn goes_with_its_bindings(url: &str, vhost: &str, jobs: &str) {
    let m = PgMeta::connect(url).await.unwrap();
    let row = serde_json::json!({});
    let key = |parts: &[&str]| mq_core::meta::key(&[&[vhost], parts].concat());
    let mine = [key(&["x", "q", jobs, "a", "{}"]), key(&["y", "q", jobs, "", "{}"])];
    let others = [key(&["x", "q", "jobs2", "a", "{}"]), key(&["x", "e", jobs, "a", "{}"])];
    for k in mine.iter().chain(&others) {
        m.put("binding", k, &row).await.unwrap();
    }
    let at = m.put("queue", &key(&[jobs]), &row).await.unwrap();
    assert!(!m.delete_queue(vhost, jobs, at - 1).await.unwrap());
    let (_, from) = m.changes_since(i64::MAX).await.unwrap();
    assert!(m.delete_queue(vhost, jobs, at).await.unwrap());
    let left: Vec<String> = m.list_vhost("binding", vhost).await.unwrap().into_iter().map(|(k, _)| k).collect();
    assert_eq!(left.len(), 2);
    assert!(others.iter().all(|k| left.contains(k)) && m.get("queue", &key(&[jobs])).await.unwrap().is_none());
    let (changes, _) = m.changes_since(from).await.unwrap();
    let gone: Vec<_> = changes.iter().filter(|c| c.value.is_none() && c.key.starts_with(&key(&[""]))).map(|c| c.key.clone()).collect();
    assert_eq!(gone, [&mine[..], &[key(&[jobs])]].concat());
    // The next write goes on from there.
    assert!(m.put("queue", &key(&["next"]), &row).await.unwrap() > changes.last().unwrap().version);
}

/// A node that is gone without a word in the middle of a write holds up the others' for half a minute at most.
#[tokio::test]
async fn a_write_that_nobody_is_behind_any_more_ends() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let (login, rest) = url.split_once('@').unwrap();
    let (host, name) = rest.split_once('/').unwrap();
    // A database of its own: the writes of the tests beside it would wait too.
    let (admin, conn) = url.parse::<tokio_postgres::Config>().unwrap().connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    let own = format!("mq_alone_{:x}", mq_core::rand_u64());
    admin.batch_execute(&format!("CREATE DATABASE {own}")).await.unwrap();
    let name = name.split_once('?').map_or(own.clone(), |(_, with)| format!("{own}?{with}"));
    let url = format!("{login}@{host}/{name}");
    // Between that node and the database: from its write's second statement on, nothing gets through any more.
    let (listener, to) = (tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), host.to_string());
    let theirs = format!("{login}@{}/{name}", listener.local_addr().unwrap());
    let (says, mut said) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        let (node, _) = listener.accept().await.unwrap();
        let ((mut from, mut back), (mut answers, mut db)) = (node.into_split(), tokio::net::TcpStream::connect(to).await.unwrap().into_split());
        tokio::spawn(async move { tokio::io::copy(&mut answers, &mut back).await });
        let mut some = vec![0; 32 << 10];
        while let Ok(n @ 1..) = from.read(&mut some).await {
            if some[..n].windows(24).any(|w| w == b"INSERT INTO mq.mq_meta (") {
                says.send(()).await.unwrap();
                std::future::pending::<()>().await;
            }
            db.write_all(&some[..n]).await.unwrap();
        }
    });
    let (gone, other) = (PgMeta::connect(&theirs).await.unwrap(), PgMeta::connect(&url).await.unwrap());
    let row = serde_json::json!({});
    let (key, theirs) = (format!("v\u{1f}alone-{:x}", mq_core::rand_u64()), row.clone());
    tokio::spawn({ let key = key.clone(); async move { gone.put("exchange", &key, &theirs).await } });
    said.recv().await.unwrap();
    // (The node itself gives up after 30 s, but nobody hears of that.)
    let began = std::time::Instant::now();
    while other.put("exchange", &key, &row).await.is_err() {}
    let took = began.elapsed();
    assert!((25..40).contains(&took.as_secs()), "{took:?}");
    drop(other);
    admin.batch_execute(&format!("DROP DATABASE {own} WITH (FORCE)")).await.unwrap();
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

/// A row is written only for the vhost that whoever writes means.
#[tokio::test]
async fn a_row_goes_into_the_vhost_that_is_meant() {
    let Ok(url) = std::env::var("ROLL_CODE_TEST_DATABASE") else { return };
    let m = PgMeta::connect(&url).await.unwrap();
    let vhost = format!("meant-{}", std::process::id());
    mq_core::meta::tests_of_stores::rows_of_a_vhost(&*m, &vhost).await;
    m.delete(mq_core::meta::kind::VHOST, &vhost).await.unwrap();
}
