//! Review rv-log: `log`'s own finding, its test against the code before its fix. A pass deletes the index
//! that says whose an early segment is, the next one the segment, which a manifest still names.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

async fn an_early_segment(quarantine: Duration) {
    let b = Bucket::new(10, Faults::default());
    let cfg = LogConfig { quarantine, ..quick() };
    let log = Log::start("n", b.objects(), cfg).await.unwrap();
    for id in ["kv/a", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy) = (log.open("kv/a").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant);
    for s in ["a", "b", "c", "d"] {
        futures::join!(say(&a, s), say(&busy, s));
    }
    // The log goes on past the index of "d"'s segment before `a` stores a state. (Without this the
    // manifest names the log from the same block on, and that index stays.)
    for i in 0..300 {
        say(&busy, &format!("before {i}")).await;
    }
    // A frame on its way while the state is stored: the tenant stays in the log.
    let last = a.append(&[b"e"]).unwrap();
    a.advance(state(1, &[])).await.unwrap();
    let manifest = String::from_utf8(log.objects().get("dblog/t/kv/a/manifest.json").await.unwrap().unwrap().to_vec()).unwrap();
    assert!(manifest.contains("\"segment\""), "it is to have a frame in a segment: {manifest}");
    a.durable(last).await.unwrap();
    for i in 0..600 {
        say(&busy, &i.to_string()).await;
    }
    let end = say(&busy, "end").await;
    busy.advance(state(end, &[])).await.unwrap();
    for _ in 0..5 {
        tokio::time::sleep(quarantine * 11 / 10).await;
        log.collect_garbage().await.unwrap();
    }
    // Everything of `a` was acknowledged, and it is still open.
    drop(a);
    let next = Log::start("m", b.objects(), LogConfig { quarantine, ..quick() }).await.unwrap();
    let mut o = next.open("kv/a").await.expect("opened");
    let mut has = Vec::new();
    while let Some(f) = futures::StreamExt::next(&mut o.replay).await {
        has.push(f.map(|f| String::from_utf8(f.payload.to_vec()).unwrap()).map_err(|e| e.to_string()));
    }
    let all: Vec<Result<String, String>> = ["b", "c", "d", "e"].map(|s| Ok(s.to_string())).to_vec();
    assert_eq!(has, all);
}

#[tokio::test]
async fn an_acknowledged_frame_in_an_early_segment_stays() {
    an_early_segment(Duration::ZERO).await;
}

/// The same with a quarantine that is waited for.
#[tokio::test]
async fn an_acknowledged_frame_in_an_early_segment_stays_beyond_the_quarantine() {
    an_early_segment(Duration::from_secs(2)).await;
}
