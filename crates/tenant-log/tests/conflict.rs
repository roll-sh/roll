//! A segment sent twice, and S3's 409 to the second while the first is being stored.

mod common;

use common::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tenant_log::*;

/// A 409 says that somebody is first, not who: it may be this node's own first request.
#[tokio::test(start_paused = true)]
async fn a_segment_that_meets_itself_is_the_nodes_own() {
    // The second request goes out while the first is stored, whatever the exact time.
    Tuning { patience: Duration::from_millis(187), ..Tuning::DEFAULT }.set();
    let b = Bucket::new(1, Faults { latency: Duration::from_millis(25), ..Default::default() });
    let log = Log::start("n", b.objects(), quick()).await.unwrap();
    let mut open = Vec::new();
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
        let t = log.open(id).await.unwrap().tenant;
        for _ in 0..4 {
            t.durable(t.append(&[b"x"]).unwrap()).await.unwrap();
        }
        open.push(t);
    }
    b.conflicts.store(true, Relaxed);
    b.faults.lock().slow = 1.0;
    let told = open[0].durable(open[0].append(&[b"y"]).unwrap()).await;
    let other = open[1].append(&[b"z"]);
    assert!(told.is_ok() && other.is_ok(), "{told:?}, and a tenant that did nothing: {other:?}");
}
