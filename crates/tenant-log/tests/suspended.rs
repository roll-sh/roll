//! A machine is suspended between storing an object and storing the state that names it. A collector may have deleted that
//! object by then, as nobody named it, so the state isn't stored: the tenant is given up, and its next open has everything
//! from the log. (The clock is the process's: one test, one thing after the other.)

mod common;

use common::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::*;

const MS: Duration = Duration::from_millis(1);
const DAY: Duration = Duration::from_secs(86_400);
static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

fn pass(hours: i64) {
    AHEAD.fetch_add(hours * 3_600_000, SeqCst);
}

async fn node(b: &Arc<Bucket>, quarantine: Duration) -> Arc<Log> {
    // Every state stays in the history.
    Tuning { clock: now, base_gap: 0, replay: 0, ..Tuning::DEFAULT }.set();
    Log::start("n", b.objects(), LogConfig { quarantine, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

async fn layer(log: &Log, t: &Tenant) -> String {
    let key = t.new_key("layer");
    log.objects().put(&key, bytes("a layer")).await.unwrap();
    key
}

async fn manifest(b: &Arc<Bucket>, id: &str) -> String {
    String::from_utf8(b.objects().get(&format!("dblog/t/{id}/manifest.json")).await.unwrap().unwrap().to_vec()).unwrap()
}

/// How a state is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Advance,
    Ahead,
    Close,
}

async fn store(t: Tenant, how: How, s: State) -> Result<()> {
    match how {
        How::Advance => t.advance(s).await,
        How::Ahead => t.advance_ahead(s.clone(), s.refs).await,
        How::Close => t.close_with(Some(s)).await.map(drop),
    }
}

/// `hours` pass on the wall clock before a new object is named.
async fn a_new_object(how: How, hours: i64, quarantine: Duration, stored: bool) {
    let what = format!("{how:?}, {hours} hours, quarantine {quarantine:?}");
    let b = Bucket::new(1, Faults::default());
    let log = node(&b, quarantine).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    let last = say(&t, "2").await;
    let key = layer(&log, &t).await;
    pass(hours);
    let r = store(t, how, state(last, &[&key])).await;
    let there = manifest(&b, "kv/a").await.contains(&key);
    let mut o = log.open("kv/a").await.unwrap();
    if stored {
        assert!(r.is_ok() && there, "{what}: {r:?}");
        assert_eq!(texts(&mut o).await, Vec::<String>::new(), "{what}");
        return;
    }
    assert!(matches!(r, Err(Error::Fenced(_))) && !there, "{what}: {r:?}, named: {there}");
    // Nothing is lost, and it goes on: with an object of the new open.
    assert_eq!(texts(&mut o).await, ["1", "2"], "{what}");
    let last = say(&o.tenant, "3").await;
    let key = layer(&log, &o.tenant).await;
    o.tenant.advance(state(last, &[&key])).await.unwrap();
    assert!(manifest(&b, "kv/a").await.contains(&key), "{what}");
}

/// What a branch or a restore begins with is old, and rightly named.
async fn a_branch(at_now: bool) {
    let b = Bucket::new(2, Faults::default());
    let log = node(&b, DAY).await;
    log.create("kv/a", state(0, &[]), DAY * 30).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let first = say(&t, "1").await;
    let old = layer(&log, &t).await;
    t.advance(state(first, &[&old])).await.unwrap();
    let last = say(&t, "2").await;
    if !at_now {
        let newer = layer(&log, &t).await;
        t.advance(state(last, &[&newer])).await.unwrap();
    }
    t.close().await.unwrap();
    pass(72);
    log.branch("kv/a", "kv/b", if at_now { At::Now } else { At::Lsn(first) }, Duration::ZERO).await.unwrap();
    pass(72);
    let mut o = log.open("kv/b").await.unwrap();
    assert_eq!((o.state.refs.clone(), texts(&mut o).await.len()), (vec![old.clone()], usize::from(at_now)));
    let last = say(&o.tenant, "3").await;
    let new = layer(&log, &o.tenant).await;
    o.tenant.advance(state(last, &[&old, &new])).await.unwrap();
    // It's named since: as old as it likes.
    pass(72);
    let last = say(&o.tenant, "4").await;
    let new = [new, layer(&log, &o.tenant).await];
    o.tenant.advance(state(last, &[&old, &new[0], &new[1]])).await.unwrap();
    let m = manifest(&b, "kv/b").await;
    assert!([&old, &new[0], &new[1]].iter().all(|k| m.contains(k.as_str())));
}

/// The manifest is sent, and a second time as no answer comes. In between the machine was suspended.
async fn sent_again_after_a_day() {
    let b = Bucket::new(3, Faults::default());
    let log = node(&b, DAY).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let last = say(&t, "1").await;
    let key = layer(&log, &t).await;
    // The first is on its way for 300 ms, and is refused then. The second would be stored at once.
    b.faults.lock().latency = MS * 600;
    let names = state(last, &[&key]);
    let stored = tokio::spawn(async move { t.advance(names).await });
    tokio::time::sleep(MS * 50).await;
    b.faults.lock().latency = Duration::ZERO;
    pass(30);
    tokio::time::sleep(MS * 150).await;
    b.faults.lock().refused = 1.0;
    let r = stored.await.unwrap();
    b.faults.lock().refused = 0.0;
    assert!(matches!(r, Err(Error::Fenced(_))) && !manifest(&b, "kv/a").await.contains(&key), "{r:?}");
    assert_eq!(texts(&mut log.open("kv/a").await.unwrap()).await, ["1"]);
}

#[tokio::test(start_paused = true)]
async fn a_state_that_comes_too_long_after_its_objects_isnt_stored() {
    for how in [How::Advance, How::Ahead, How::Close] {
        // Set back by as much, the clock can't say how long it was.
        for (hours, stored) in [(0, true), (11, true), (13, false), (72, false), (-11, true), (-13, false)] {
            a_new_object(how, hours, DAY, stored).await;
        }
        a_new_object(how, 72, Duration::ZERO, true).await;
    }
    a_branch(true).await;
    a_branch(false).await;
    sent_again_after_a_day().await;
}
