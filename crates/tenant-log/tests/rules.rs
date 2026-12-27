//! Rules that guard acknowledged data and that no other test missed when a review took them out (rv-log,
//! 2026-12-27), one test for each. Its mutation is named where the rule is.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

/// An index covers eight segments.
async fn node(name: &str, b: &Arc<Bucket>, quarantine: Duration) -> Arc<Log> {
    Tuning { block: 8, ..Tuning::DEFAULT }.set();
    Log::start(name, b.objects(), LogConfig { quarantine, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// The log that a tenant's manifest names.
async fn log_of(b: &Arc<Bucket>, id: &str) -> String {
    let raw = b.objects().get(&format!("dblog/t/{id}/manifest.json")).await.unwrap().unwrap();
    serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["run"]["log"].as_str().expect("it names a log").into()
}

/// The manifest that names the log is long on its way, and the log, which stores nothing meanwhile, gets a new
/// name for another tenant. The frame goes to a log that the stored manifest names, or it isn't acknowledged.
/// (a-commit-goes-to-whatever-log)
#[tokio::test(start_paused = true)]
async fn a_frame_goes_to_the_log_its_manifest_names() {
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let log = node("n", &slow, Duration::from_secs(8)).await;
    let mut open = Vec::new();
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), LONG).await.unwrap();
        open.push(log.open(id).await.unwrap().tenant);
        say(open.last().unwrap(), "1").await;
        say(open.last().unwrap(), "2").await;
    }
    slow.hold(Some("kv/a/manifest"));
    let last = open[0].append(&[b"3"]).unwrap();
    // Longer than a quarter of the quarantine.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    say(&open[1], "3").await;
    slow.hold(None);
    open[0].durable(last).await.unwrap();
    // (That one is in the manifest, too.)
    say(&open[0], "4").await;
    slow.die();
    let next = node("m", &b, Duration::from_secs(8)).await;
    assert_eq!(texts(&mut next.open("kv/a").await.unwrap()).await, ["1", "2", "3", "4"]);
}

/// Where the next segment was to go there is one of somebody else's. Whoever that is, nothing more is written to
/// that log. (a-lost-log-goes-on)
#[tokio::test(start_paused = true)]
async fn a_log_that_somebody_else_writes_to_is_left() {
    let b = Bucket::new(2, Faults::default());
    let log = node("n", &b, LONG).await;
    let (t, _other) = two_in_a_log(&log).await;
    say(&t, "4").await;
    let first = log_of(&b, "kv/a").await;
    let end = end_of(&b, &first).await;
    let theirs = b.objects().get(&format!("dblog/seg/{first}{}", number(end))).await.unwrap().unwrap();
    b.objects().put(&format!("dblog/seg/{first}{}", number(end + 1)), theirs).await.unwrap();
    let last = t.append(&[b"5"]).unwrap();
    assert!(matches!(t.durable(last).await, Err(Error::Unknown(_))));
    let t = log.open("kv/a").await.unwrap().tenant;
    for s in ["6", "7", "8", "9"] {
        say(&t, s).await;
    }
    assert_ne!(log_of(&b, "kv/a").await, first);
}

/// What a new owner found in the log of one that died is only in its memory until it writes. Somebody changes
/// the retention before that. (found-frames-lost-on-adoption)
#[tokio::test]
async fn frames_found_in_a_dead_owners_log_outlive_a_change_of_the_manifest() {
    let b = Bucket::new(3, Faults::default());
    let dies = b.another();
    let one = node("n", &dies, LONG).await;
    one.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = one.open("kv/a").await.unwrap().tenant;
    for s in ["1", "2", "3", "4"] {
        say(&t, s).await;
    }
    dies.die();
    let (two, three) = (node("m", &b, LONG).await, node("o", &b, LONG).await);
    let t = two.open("kv/a").await.unwrap().tenant;
    three.set_retention("kv/a", LONG * 2).await.unwrap();
    t.close().await.unwrap();
    assert_eq!(texts(&mut three.open("kv/a").await.unwrap()).await, ["1", "2", "3", "4"]);
}

/// The part of a segment's key that is its own.
fn number(n: u64) -> String {
    format!("/{n:016}.zst")
}

/// The highest segment of a log.
async fn end_of(b: &Arc<Bucket>, log: &str) -> u64 {
    let last = b.objects().list(&format!("dblog/seg/{log}/")).await.unwrap().into_iter().map(|o| o.0).max();
    last.map_or(0, |k| k.rsplit('/').next().unwrap().trim_end_matches(".zst").parse().unwrap())
}

/// Two tenants of one node, both writing to its log.
async fn two_in_a_log(log: &Arc<Log>) -> (Tenant, Tenant) {
    two_with(log, LONG).await
}

async fn two_with(log: &Arc<Log>, retention: Duration) -> (Tenant, Tenant) {
    let mut open = Vec::new();
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), retention).await.unwrap();
        let t = log.open(id).await.unwrap().tenant;
        for s in ["1", "2", "3"] {
            say(&t, s).await;
        }
        open.push(t);
    }
    let b = open.pop().unwrap();
    (open.pop().unwrap(), b)
}

/// "5" is stored while "4", before it, meets the fence of another tenant and goes up again behind it. A state
/// stored just then mustn't name the log from after "5" on. (gap-forgotten-at-advance)
#[tokio::test(start_paused = true)]
async fn a_state_stored_while_a_frame_goes_up_again_forgets_none_behind_it() {
    let b = Bucket::new(4, Faults::default());
    let slow = b.another();
    let (one, two) = (node("n", &slow, LONG).await, node("m", &b, LONG).await);
    // No history: the note that it begins would wait behind what goes up again.
    let (a, lost) = two_with(&one, Duration::ZERO).await;
    let k = end_of(&b, &log_of(&b, "kv/a").await).await + 1;
    slow.hold(Some(&number(k)));
    lost.append(&[b"lost"]).unwrap();
    a.append(&[b"4"]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let last = a.append(&[b"5"]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (stored, ()) = futures::join!(a.advance(state(1, &[])), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        two.open("kv/b").await.unwrap();
        // What was to be number `k` finds the fence, and is on its way as `k + 2`.
        slow.hold(Some(&number(k + 2)));
    });
    stored.unwrap();
    slow.hold(None);
    a.durable(last).await.unwrap();
    slow.die();
    assert_eq!(texts(&mut two.open("kv/a").await.unwrap()).await, ["2", "3", "4", "5"]);
}

/// An upload proves that nobody has fenced the log at the time it began, not when its answer came: by then
/// a fence may be there for long. (proved-by-the-end)
#[tokio::test(start_paused = true)]
async fn what_an_upload_proves_is_as_old_as_its_beginning() {
    let b = Bucket::new(5, Faults::default());
    let slow = b.another();
    let log = node("n", &slow, Duration::from_secs(8)).await;
    let (x, y) = two_in_a_log(&log).await;
    let k = end_of(&b, &log_of(&b, "kv/a").await).await + 1;
    slow.hold(Some("dblog/seg/"));
    let first = x.append(&[b"4"]).unwrap();
    tokio::time::sleep(Duration::from_millis(2400)).await;
    let second = y.append(&[b"4"]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    slow.hold(Some(&number(k + 1)));
    x.durable(first).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3200)).await;
    slow.hold(None);
    // More than half a quarantine after the last proof.
    assert!(matches!(y.durable(second).await, Err(Error::Unknown(_))));
}

/// The log gets a new name in the middle of a block, with the same owners. The first index of the new one says
/// nothing of the old one's segments. (the-old-logs-block-is-kept)
#[tokio::test(start_paused = true)]
async fn the_index_of_a_new_log_has_nothing_of_the_one_before() {
    let b = Bucket::new(6, Faults::default());
    let dies = b.another();
    let log = node("n", &dies, Duration::from_secs(8)).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let mut all = Vec::new();
    let mut names = Vec::new();
    for part in 0..2 {
        for i in 0..if part == 0 { 8 } else { 20 } {
            all.push(format!("{part} {i}"));
            say(&t, all.last().unwrap()).await;
        }
        names.push(log_of(&b, "kv/a").await);
        tokio::time::sleep(Duration::from_millis(2500)).await;
    }
    assert_ne!(names[0], names[1]);
    let idx = async |log: &str| b.objects().list(&format!("dblog/idx/{log}/")).await.unwrap().len();
    assert_eq!((idx(&names[0]).await, idx(&names[1]).await > 0), (0, true));
    let first = b.objects().get(&format!("dblog/idx/{}{}", names[1], number(8))).await.unwrap().unwrap();
    let first: serde_json::Value = serde_json::from_slice(&zstd::decode_all(&first[..]).unwrap()).unwrap();
    assert_eq!(first["entries"].as_array().unwrap().iter().filter(|e| e[1]["l"].as_u64().unwrap() >= e[1]["f"].as_u64().unwrap()).count(), 8);
    dies.die();
    assert_eq!(texts(&mut node("m", &b, LONG).await.open("kv/a").await.unwrap()).await, all);
}

/// The seventh segment of a block is given up while the eighth is stored. No index is made of a block that
/// nobody knows whole: whoever takes the tenants over would believe it. (an-old-log-gets-an-index)
#[tokio::test(start_paused = true)]
async fn a_log_that_was_given_up_gets_no_index_of_its_last_block() {
    let b = Bucket::new(7, Faults::default());
    let slow = b.another();
    let log = node("n", &slow, Duration::from_secs(8)).await;
    let (x, y) = two_in_a_log(&log).await;
    let name = log_of(&b, "kv/a").await;
    let mut all: Vec<String> = ["1", "2", "3"].map(String::from).into();
    while end_of(&b, &name).await < 6 {
        all.push(format!("{}", all.len() + 1));
        say(&x, all.last().unwrap()).await;
    }
    slow.hold(Some(&number(7)));
    let lost = x.append(&[b"given up"]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    y.append(&[b"stored"]).unwrap();
    assert!(x.durable(lost).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(end_of(&b, &name).await, 8);
    slow.die();
    assert_eq!(texts(&mut node("m", &b, LONG).await.open("kv/a").await.unwrap()).await, all);
}
