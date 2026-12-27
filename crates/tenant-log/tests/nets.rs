//! The collector's safety checks: what it leaves alone when something is wrong that shouldn't be. Each has a
//! test that damages just that. Without them a pass would delete what somebody needs, or say nothing
//! (rv-log, 2026-12-27; its mutation is named where the check is).

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

/// An index covers eight segments.
async fn node(name: &str, b: &Arc<Bucket>) -> Arc<Log> {
    Tuning { block: 8, ..Tuning::DEFAULT }.set();
    Log::start(name, b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

async fn layer(log: &Log, t: &Tenant, covered: Lsn) -> String {
    let key = t.new_key("layer");
    log.objects().put(&key, bytes(&"x".repeat(1000))).await.unwrap();
    t.advance(state(covered, &[&key])).await.unwrap();
    key
}

async fn keys(b: &Arc<Bucket>, prefix: &str) -> Vec<String> {
    let directory = &prefix[..=prefix.rfind('/').unwrap()];
    b.objects().list(directory).await.unwrap().into_iter().map(|o| o.0).filter(|k| k.starts_with(prefix)).collect()
}

/// Four passes. What the last one left alone.
async fn passes(log: &Log) -> Vec<String> {
    let mut held = Vec::new();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(3)).await;
        held = log.collect_garbage().await.unwrap().held;
    }
    held
}

fn says(held: &[String], what: &str) {
    assert!(held.iter().any(|h| h.contains(what)), "nobody says {what:?}: {held:?}");
}

/// `kv/a` has a frame in an early segment, which its manifest names, and `kv/busy` wrote 40 more to the log, which
/// nobody needs any more.
async fn a_frame_among_garbage(b: &Arc<Bucket>) -> (Arc<Log>, Tenant, Tenant, String) {
    let log = node("n", b).await;
    let mut open = Vec::new();
    for id in ["kv/a", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
        let t = log.open(id).await.unwrap().tenant;
        for s in ["1", "2", "3", "4"] {
            say(&t, s).await;
        }
        open.push(t);
    }
    let (busy, a) = (open.pop().unwrap(), open.pop().unwrap());
    // On its way while the state is stored: the manifest goes on naming the log, and the segment of "4".
    let last = a.append(&[b"5"]).unwrap();
    a.advance(state(1, &[])).await.unwrap();
    a.durable(last).await.unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&b.objects().get("dblog/t/kv/a/manifest.json").await.unwrap().unwrap()).unwrap();
    let text = manifest["pieces"].to_string();
    let named = keys(b, "dblog/seg/").await.into_iter().find(|k| text.contains(&format!("\"seq\":{}", k.rsplit('/').next().unwrap().trim_end_matches(".zst").parse::<u64>().unwrap()))).expect("a segment that its manifest names");
    let mut last = 0;
    for i in 0..40 {
        last = say(&busy, &i.to_string()).await;
    }
    busy.advance(state(last, &[])).await.unwrap();
    log.flush().await.unwrap();
    (log, a, busy, named)
}

/// A manifest names a segment that isn't there. It is said, and nothing more goes of that log.
/// (named-segments-are-not-checked, a-held-log-goes)
#[tokio::test]
async fn a_segment_that_a_manifest_names_and_is_gone_stops_its_log() {
    let b = Bucket::new(1, Faults::default());
    let (log, _a, _busy, named) = a_frame_among_garbage(&b).await;
    let was = b.objects().get(&named).await.unwrap().unwrap();
    b.objects().delete(&named).await.unwrap();
    let before = keys(&b, "dblog/seg/n.").await;
    says(&passes(&log).await, "which is gone");
    assert_eq!(keys(&b, "dblog/seg/n.").await.len(), before.len(), "segments went from a log that is held");
    b.objects().put(&named, was).await.unwrap();
    assert_eq!(passes(&log).await, Vec::<String>::new());
    let left = keys(&b, "dblog/seg/n.").await;
    assert!(left.len() < before.len() && left.contains(&named), "{} of {}", left.len(), before.len());
}

/// Of a tenant whose manifest can't be read nobody knows what it needs of a log. (a-log-with-a-held-tenant-goes)
#[tokio::test]
async fn a_log_stays_while_the_manifest_of_one_in_it_is_unreadable() {
    let b = Bucket::new(2, Faults::default());
    let (log, a, _busy, _) = a_frame_among_garbage(&b).await;
    let key = "dblog/t/kv/a/manifest.json";
    let was = b.objects().get(key).await.unwrap().unwrap();
    b.objects().put(key, bytes("{")).await.unwrap();
    let before = keys(&b, "dblog/seg/n.").await;
    says(&passes(&log).await, "unreadable");
    assert_eq!(keys(&b, "dblog/seg/n.").await, before);
    b.objects().put(key, was).await.unwrap();
    assert_eq!(passes(&log).await, Vec::<String>::new());
    drop(a);
    assert_eq!(texts(&mut node("m", &b).await.open("kv/a").await.unwrap()).await, ["2", "3", "4", "5"]);
}

/// The index of a block is gone, and its segments aren't. No pass deleted it. (any-block-may-be-gone)
#[tokio::test]
async fn a_missing_index_is_noticed_though_its_segments_are_there() {
    let b = Bucket::new(3, Faults::default());
    let (log, _a, _busy, _) = a_frame_among_garbage(&b).await;
    let index = keys(&b, "dblog/idx/n.").await.into_iter().min().unwrap();
    b.objects().delete(&index).await.unwrap();
    let before = keys(&b, "dblog/seg/n.").await;
    says(&passes(&log).await, "that alone says who needs it");
    assert_eq!(keys(&b, "dblog/seg/n.").await, before);
}

/// The index of a block is gone together with its segments, and a manifest leads there.
/// (missing-index-from-after-is-fine)
#[tokio::test]
async fn a_block_that_is_gone_from_where_a_tenant_writes_is_noticed() {
    let b = Bucket::new(4, Faults::default());
    let log = node("n", &b).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let a = log.open("kv/a").await.unwrap().tenant;
    for i in 0..30 {
        say(&a, &i.to_string()).await;
    }
    for _ in 0..500 {
        if keys(&b, "dblog/idx/n.").await.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let index = keys(&b, "dblog/idx/n.").await.into_iter().min().unwrap();
    b.objects().delete(&index).await.unwrap();
    for k in keys(&b, "dblog/seg/n.").await.into_iter().filter(|k| k.rsplit('/').next() <= index.rsplit('/').next()) {
        b.objects().delete(&k).await.unwrap();
    }
    says(&passes(&log).await, "a tenant writes there from segment");
}

/// A branch that its parent has no note of, when the parent is deleted. (the-held-are-removed)
#[tokio::test]
async fn a_deleted_parent_stays_while_a_branch_says_it_comes_from_there() {
    a_parent_without_a_note(true).await;
}

/// The same if it has no object of its own, which would keep it.
#[tokio::test]
async fn a_deleted_parent_without_objects_stays_as_well() {
    a_parent_without_a_note(false).await;
}

async fn a_parent_without_a_note(objects: bool) {
    let b = Bucket::new(5, Faults::default());
    let log = node("n", &b).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let a = log.open("kv/a").await.unwrap().tenant;
    say(&a, "1").await;
    let shared = if objects { Some(layer(&log, &a, 1).await) } else { None };
    a.close().await.unwrap();
    log.branch("kv/a", "kv/y", At::Now, LONG).await.unwrap();
    b.objects().delete("dblog/t/kv/a/b/kv/y").await.unwrap();
    log.set_retention("kv/y", LONG * 2).await.unwrap();
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    says(&passes(&log).await, "which doesn't know that");
    assert!(b.objects().exists("dblog/t/kv/a/manifest.json").await.unwrap(), "the parent's manifest");
    if let Some(shared) = shared {
        assert!(b.objects().exists(&shared).await.unwrap(), "what the branch needs");
    }
}

/// A manifest needs a key of a tenant that it doesn't say it was branched from. (doomed-though-named)
#[tokio::test]
async fn what_a_manifest_names_stays_even_if_its_owner_knows_nothing_of_it() {
    let b = Bucket::new(6, Faults::default());
    let log = node("n", &b).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let a = log.open("kv/a").await.unwrap().tenant;
    say(&a, "1").await;
    let shared = layer(&log, &a, 1).await;
    log.branch("kv/a", "kv/y", At::Now, LONG).await.unwrap();
    b.objects().delete("dblog/t/kv/a/b/kv/y").await.unwrap();
    log.set_retention("kv/y", LONG * 2).await.unwrap();
    let key = "dblog/t/kv/y/manifest.json";
    let mut m: serde_json::Value = serde_json::from_slice(&b.objects().get(key).await.unwrap().unwrap()).unwrap();
    m["parent"] = serde_json::Value::Null;
    b.objects().put(key, serde_json::to_vec(&m).unwrap().into()).await.unwrap();
    // The parent lets go of it.
    layer(&log, &a, 1).await;
    log.flush().await.unwrap();
    says(&passes(&log).await, "which its owner doesn't know");
    assert!(b.objects().exists(&shared).await.unwrap());
}

/// A pass is about to remove a deleted tenant. Another one was faster, and the name is in use again.
/// (no-second-look-at-the-deleted)
#[tokio::test]
async fn a_name_that_is_in_use_again_is_not_removed_by_a_slow_pass() {
    let b = Bucket::new(7, Faults::default());
    let slow = b.another();
    let (log, late) = (node("n", &b).await, node("m", &slow).await);
    for id in ["kv/a", "kv/z"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let z = log.open("kv/z").await.unwrap().tenant;
    say(&z, "1").await;
    layer(&log, &z, 1).await;
    // In one pass: an object of `kv/z` goes, which the slow pass is held at, and then `kv/a`.
    layer(&log, &z, 1).await;
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    slow.hold(Some("dblog/t/kv/z/o/"));
    let mut held = false;
    let mut pass = tokio::spawn(async move { late.collect_garbage().await.map(|_| late) });
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_millis(100), &mut pass).await {
            Err(_) => {
                held = true;
                break;
            }
            Ok(done) => {
                let late = done.unwrap().unwrap();
                pass = tokio::spawn(async move { late.collect_garbage().await.map(|_| late) });
            }
        }
    }
    assert!(held, "no pass came to the object it was to be held at");
    passes(&log).await;
    assert!(!b.objects().exists("dblog/t/kv/a/manifest.json").await.unwrap(), "the faster pass removes it");
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    slow.hold(None);
    pass.await.unwrap().unwrap();
    log.open("kv/a").await.expect("a new tenant in an old name");
}
