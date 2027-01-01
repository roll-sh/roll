//! What a history costs: about what was written, however often a product writes everything anew. Time is virtual.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
/// What the product's data takes, all of it in one object that each state has anew.
const DATA: usize = 10_000;

fn noise(n: usize) -> Vec<u8> {
    (0..n).map(|_| rand::random()).collect()
}

async fn database(seed: u64, retention: Duration) -> (Arc<Log>, Tenant) {
    Tuning { clock: virtual_ms, base_gap: 100, replay: 200_000, inline: 50, ..Tuning::DEFAULT }.set();
    let b = Bucket::new(seed, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: HOUR, ..quick() }).await.unwrap();
    log.create("kv/a", state(0, &[]), retention).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    (log, t)
}

async fn object(log: &Log, t: &Tenant, kind: &str, bytes: usize) -> String {
    let key = t.new_key(kind);
    log.objects().put(&key, noise(bytes).into()).await.unwrap();
    key
}

async fn write(t: &Tenant, bytes: &[u8]) -> Lsn {
    let lsn = t.append(&[bytes]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// All states in the history but the oldest hold at most twice the log, and each moment is there.
#[tokio::test(start_paused = true)]
async fn states_hold_no_more_than_twice_what_was_written() {
    let (log, t) = database(1, HOUR * 1000).await;
    for i in 1..=200u64 {
        tokio::time::sleep(MINUTE).await;
        let lsn = write(&t, &noise(3000)).await;
        let data = object(&log, &t, "data", 10 * DATA).await;
        t.advance(state(lsn, &[&data])).await.unwrap();
        let (all, written) = (log.stored_bytes("kv/a").await.unwrap().0, 3000 * i);
        assert!(all < 20 * DATA as u64 + 3 * written + written / 4 + 15_000, "{all} bytes after {written} were written");
    }
    for at in (0..=200).step_by(7) {
        let to = format!("kv/{at}");
        log.branch("kv/a", &to, At::Lsn(at), Duration::ZERO).await.unwrap();
        let mut o = log.open(&to).await.unwrap();
        assert_eq!(o.state.covered + frames(&mut o).await.len() as u64, at);
    }
}

/// A product that is slow at it goes back to any moment with less to replay.
#[tokio::test(start_paused = true)]
async fn a_product_says_how_much_it_replays_at_most() {
    let (log, t) = database(4, HOUR * 1000).await;
    t.replays_at_most(20_000);
    for i in 1..=60u64 {
        tokio::time::sleep(MINUTE).await;
        let lsn = write(&t, &noise(3000)).await;
        let data = object(&log, &t, "data", 10 * DATA).await;
        t.advance(state(lsn, &[&data])).await.unwrap();
        log.branch("kv/a", &format!("kv/{i}"), At::Lsn(i - 1), Duration::ZERO).await.unwrap();
        let replayed = frames(&mut log.open(&format!("kv/{i}")).await.unwrap()).await.len();
        assert!(replayed <= 8, "{replayed} frames of 3 KB");
    }
}

/// Large commits alone: the log only names their objects, and they are written data all the same.
#[tokio::test(start_paused = true)]
async fn what_is_written_beside_the_log_makes_history_go_on_too() {
    let (log, t) = database(2, HOUR * 10).await;
    let mut lsn = 0;
    for i in 0..1500 {
        tokio::time::sleep(MINUTE).await;
        let (data, large) = (object(&log, &t, "data", DATA).await, object(&log, &t, "large", 500).await);
        t.advance_ahead(state(lsn, &[&data, &large]), vec![large.clone()]).await.unwrap();
        lsn = write(&t, large.as_bytes()).await;
        if i % 50 == 0 && i > 1000 {
            let goes_back = virtual_ms() - log.oldest_ms("kv/a").await.unwrap();
            // Ten hours, and until the next state is as old: half of what the data takes is written in ten minutes.
            assert!((600..630).contains(&(goes_back / 60_000)), "{goes_back} ms");
        }
    }
}

/// Hardly anything is written: what was deleted goes all the same, a little later than the history promises.
#[tokio::test(start_paused = true)]
async fn a_history_gets_at_most_twice_as_old_as_it_should() {
    let (log, t) = database(3, HOUR * 10).await;
    for i in 0..100 {
        tokio::time::sleep(HOUR).await;
        let lsn = write(&t, b"a little").await;
        let data = object(&log, &t, "data", DATA).await;
        t.advance(state(lsn, &[&data])).await.unwrap();
        if i > 25 {
            let goes_back = virtual_ms() - log.oldest_ms("kv/a").await.unwrap();
            assert!((10..=22).contains(&(goes_back / 3_600_000)), "{goes_back} ms");
        }
    }
}

/// A state in the history that is damaged or gone costs the moments that begin there, and nothing else: new states are stored, one for a
/// large commit too, and what comes after can be gone back to.
#[tokio::test(start_paused = true)]
async fn damage_in_the_history_stops_no_writing() {
    for damaged in [true, false] {
        let (log, t) = database(5 + u64::from(damaged), HOUR * 1000).await;
        // Too large for the manifest once it's history.
        let big = |covered: Lsn, refs: &[&str]| State { state: serde_json::json!({ "at": covered, "noise": noise(5000) }), ..state(covered, refs) };
        let mut lsn = write(&t, b"one").await;
        t.advance(big(lsn, &[])).await.unwrap();
        tokio::time::sleep(HOUR * 1001).await;
        lsn = write(&t, b"two").await;
        t.advance(big(lsn, &[])).await.unwrap();
        t.close().await.unwrap();
        let bases: Vec<String> = log.objects().list("dblog/t/kv/a/h/").await.unwrap().into_iter().map(|o| o.0).filter(|k| k.ends_with(".base")).collect();
        assert!(!bases.is_empty());
        for key in &bases {
            match damaged {
                true => log.objects().put(key, bytes("not that")).await.unwrap(),
                false => log.objects().delete(key).await.unwrap(),
            }
        }
        let t = log.open("kv/a").await.unwrap().tenant;
        let large = object(&log, &t, "large", 5000).await;
        t.advance_ahead(big(lsn, &[&large]), vec![large.clone()]).await.unwrap();
        lsn = write(&t, large.as_bytes()).await;
        t.advance(big(lsn, &[])).await.unwrap();
        write(&t, b"more").await;
        log.branch("kv/a", "kv/b", At::Lsn(lsn), Duration::ZERO).await.unwrap();
        assert_eq!(log.open("kv/b").await.unwrap().state.covered, lsn);
        log.flush().await.unwrap();
        assert!(log.objects().exists(&large).await.unwrap());
    }
}
