//! What a newer release wrote is refused, left as it is, and in nobody else's way (docs/databases/README.md, "What a release may
//! write").

mod common;

use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);
/// Long before anybody would give up on storage.
const SOON: Duration = Duration::from_secs(5);

async fn node(name: &str, b: &Arc<Bucket>) -> Arc<Log> {
    Log::start(name, b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Result<Lsn> {
    let lsn = t.append(&[what.as_bytes()])?;
    t.durable(lsn).await.map(|()| lsn)
}

/// A new tenant that is open, and a state of it with an object.
async fn tenant(log: &Arc<Log>, id: &str) -> (Tenant, String) {
    log.create(id, state(0, &[]), LONG).await.unwrap();
    let t = log.open(id).await.unwrap().tenant;
    say(&t, "one").await.unwrap();
    let key = t.new_key("table");
    log.objects().put(&key, bytes("rows")).await.unwrap();
    t.advance(state(1, &[&key])).await.unwrap();
    say(&t, "two").await.unwrap();
    (t, key)
}

fn manifest_of(id: &str) -> String {
    format!("dblog/t/{id}/manifest.json")
}

/// As a newer release might write it: little of it is what it was.
fn newer(m: &mut Value) {
    m["v"] = json!(2);
    m["pieces"] = json!("all in one object");
    m["objects"] = m["state"]["refs"].take();
}

async fn rewrite(b: &Arc<Bucket>, id: &str, change: impl FnOnce(&mut Value)) {
    let (objects, key) = (b.objects(), manifest_of(id));
    let mut m = serde_json::from_slice(&objects.get(&key).await.unwrap().unwrap()).unwrap();
    change(&mut m);
    objects.put(&key, serde_json::to_vec(&m).unwrap().into()).await.unwrap();
}

async fn stored(b: &Arc<Bucket>, prefix: &str) -> Vec<(String, Vec<u8>)> {
    b.all().await.into_iter().filter(|(k, _)| k.starts_with(prefix)).collect()
}

#[track_caller]
fn refused<T: std::fmt::Debug>(r: Result<T>) {
    let e = r.unwrap_err();
    assert!(e.is_newer() && !is_damage(&anyhow::Error::from(e)));
}

/// Twice, as what goes is gone only then: until nothing more does.
async fn collect(log: &Log) -> Collected {
    let mut last = Collected::default();
    for _ in 0..4 {
        last = log.collect_garbage().await.unwrap();
    }
    last
}

#[tokio::test]
async fn a_tenant_that_a_newer_release_wrote_is_refused_and_stays_as_it_is() {
    let b = Bucket::new(1, Faults::default());
    let log = node("one", &b).await;
    for id in ["kv/new", "kv/gone"] {
        tenant(&log, id).await.0.close().await.unwrap();
    }
    log.branch("kv/new", "kv/branch", At::Now, LONG).await.unwrap();
    // Whether the rest of it can be read or not.
    for change in [newer as fn(&mut Value), |m| (m["v"], m["also"]) = (json!(2), json!(["dblog/t/kv/new/o/another"]))] {
        rewrite(&b, "kv/new", change).await;
        let before = stored(&b, "dblog/t/kv/new/").await;
        let log = node("two", &b).await;
        refused(log.open("kv/new").await.map(|_| ()));
        refused(log.delete("kv/new").await);
        refused(log.branch("kv/new", "kv/more", At::Now, LONG).await);
        refused(log.set_retention("kv/new", Duration::ZERO).await);
        refused(log.stored_bytes("kv/new").await);
        refused(log.oldest_ms("kv/new").await);
        // The others' garbage goes; and nobody has to look.
        let done = collect(&log).await;
        assert!(done.held.is_empty() && done.newer.iter().any(|n| n.starts_with("kv/new: ") && n.contains("newer release")), "{done:?}");
        assert!(stored(&b, "dblog/t/kv/new/").await == before);
    }
    let log = node("three", &b).await;
    log.delete("kv/gone").await.unwrap();
    log.flush().await.unwrap();
    collect(&log).await;
    assert_eq!(stored(&b, "dblog/t/kv/gone/").await, []);
    assert_eq!(texts(&mut log.open("kv/branch").await.unwrap()).await, ["two"], "what it shares with its parent is there");
}

/// Damage beside it is still told.
#[tokio::test]
async fn what_is_damaged_isnt_called_newer() {
    let b = Bucket::new(2, Faults::default());
    let log = node("one", &b).await;
    for id in ["kv/new", "kv/bad"] {
        tenant(&log, id).await.0.close().await.unwrap();
    }
    rewrite(&b, "kv/new", newer).await;
    rewrite(&b, "kv/bad", |m| m["pieces"] = json!("nothing")).await;
    let e = log.open("kv/bad").await.map(|_| ()).unwrap_err();
    assert!(!e.is_newer() && is_damage(&anyhow::Error::from(e)));
    let done = collect(&log).await;
    assert!(done.held.iter().any(|h| h.starts_with("kv/bad: ")) && !done.held.iter().any(|h| h.starts_with("kv/new")), "{done:?}");
    assert!(done.newer.iter().any(|h| h.starts_with("kv/new: ")), "{done:?}");
}

/// An index of a log, a segment without one, and the collection's book.
#[tokio::test]
async fn what_the_log_keeps_for_itself_is_refused_too() {
    let b = Bucket::new(3, Faults::default());
    let log = node("newer", &b).await;
    let (t, _) = tenant(&log, "kv/a").await;
    for n in 0..300 {
        say(&t, &n.to_string()).await.unwrap();
    }
    log.flush().await.unwrap();
    // (Its owner died.)
    drop((t, log));
    let log = node("other", &b).await;
    tenant(&log, "kv/gone").await.0.close().await.unwrap();
    log.delete("kv/gone").await.unwrap();
    log.flush().await.unwrap();
    let objects = b.objects();
    let of = async |prefix: &str| stored(&b, prefix).await.into_iter().filter(|(k, _)| k.contains("/newer.")).collect::<Vec<_>>();

    let index = of("dblog/idx/").await.remove(0);
    let mut json: Value = serde_json::from_slice(&zstd::decode_all(&index.1[..]).unwrap()).unwrap();
    (json["v"], json["entries"]) = (json!(2), json!({}));
    objects.put(&index.0, zstd::encode_all(&serde_json::to_vec(&json).unwrap()[..], 3).unwrap().into()).await.unwrap();
    let before = (of("dblog/seg/").await, of("dblog/idx/").await);
    refused(log.open("kv/a").await.map(|_| ()));
    let done = collect(&log).await;
    assert!(done.held.is_empty() && done.newer.iter().any(|n| n.starts_with("newer.")), "{done:?}");
    assert!((of("dblog/seg/").await, of("dblog/idx/").await) == before);
    assert_eq!(stored(&b, "dblog/t/kv/gone/").await, [], "the other log's garbage goes");

    objects.put(&index.0, index.1.into()).await.unwrap();
    let (last, mut segment) = of("dblog/seg/").await.pop().unwrap();
    segment[3] = b'2';
    objects.put(&last, segment.into()).await.unwrap();
    let before = of("dblog/seg/").await;
    refused(log.open("kv/a").await.map(|_| ()));
    let done = collect(&log).await;
    assert!(done.held.is_empty() && done.newer.iter().any(|n| n.starts_with("newer.")), "{done:?}");
    assert!(of("dblog/seg/").await == before);

    objects.put("dblog/gc/book.zst", zstd::encode_all(&br#"{"v":2}"#[..], 3).unwrap().into()).await.unwrap();
    let before = b.all().await;
    let done = collect(&log).await;
    assert!(done.held.is_empty() && done.newer.len() == 1 && done.blind && done.next_ms.is_some(), "{done:?}");
    assert!(b.all().await == before);
}

/// It hears so with its next write, and not once it would have given up on storage. What it was about to acknowledge it doesn't.
#[tokio::test]
async fn an_owner_whose_tenant_a_newer_release_took_stops_at_once() {
    let b = Bucket::new(4, Faults::default());
    let log = node("one", &b).await;
    let taken = |m: &mut Value| {
        newer(m);
        (m["wrote"], m["past"]) = (json!(1), json!({ "nobody": "knows this" }));
    };
    let ended = |r: &Error| matches!(r, Error::Fenced(_) | Error::Unknown(_));

    // With a state.
    let (t, key) = tenant(&log, "kv/a").await;
    rewrite(&b, "kv/a", taken).await;
    let before = stored(&b, "dblog/t/kv/a/manifest").await;
    let e = tokio::time::timeout(SOON, t.advance(state(2, &[&key]))).await.expect("it stops at once").unwrap_err();
    assert!(ended(&e), "{e:?}");
    assert!(ended(&say(&t, "more").await.unwrap_err()));
    assert!(stored(&b, "dblog/t/kv/a/manifest").await == before);

    // With the first commit after it was opened, which takes the tenant over.
    let (t, _) = tenant(&log, "kv/b").await;
    t.close().await.unwrap();
    let t = log.open("kv/b").await.unwrap().tenant;
    rewrite(&b, "kv/b", taken).await;
    let before = stored(&b, "dblog/t/kv/b/manifest").await;
    let e = tokio::time::timeout(SOON, say(&t, "more")).await.expect("it stops at once").unwrap_err();
    assert!(ended(&e), "{e:?}");
    assert!(stored(&b, "dblog/t/kv/b/manifest").await == before);
    // Who is on the same node goes on.
    let (other, _) = tenant(&log, "kv/c").await;
    say(&other, "three").await.unwrap();
}

/// But storage that doesn't answer for a while isn't that: the write goes on until it's stored.
#[tokio::test]
async fn an_owner_goes_on_when_storage_fails_where_it_would_have_heard_of_another() {
    let b = Bucket::new(5, Faults::default());
    let (log, other) = (node("one", &b).await, node("two", &b).await);
    for opened in [false, true] {
        let id = if opened { "kv/a" } else { "kv/b" };
        let (mut t, key) = tenant(&log, id).await;
        if opened {
            t.close().await.unwrap();
            t = log.open(id).await.unwrap().tenant;
        }
        // Its write is refused, as somebody changed how long history is kept; and it can't look who that was.
        other.set_retention(id, Duration::from_secs(3600)).await.unwrap();
        b.unread.store(8, Relaxed);
        match opened {
            true => _ = say(&t, "three").await.unwrap(),
            false => t.advance(state(2, &[&key])).await.unwrap(),
        }
        assert_eq!(b.unread.load(Relaxed), 0, "that did happen");
        say(&t, "four").await.unwrap();
        t.close().await.unwrap();
        let said = texts(&mut other.open(id).await.unwrap()).await;
        assert_eq!(said, if opened { vec!["two", "three", "four"] } else { vec!["four"] });
    }
}

/// A key that a tenant lets go of may be a branch's still. If a newer release wrote the branch, it can't be told here: what it noted of
/// the key, and when, is in a log that this one may not be able to read. The branch's own manifest is what keeps the key then.
///
/// Such a later note isn't in this test, as nothing can write one yet. The release that raises `manifest::KNOWS` adds it: the branch lets
/// go of the key later than its parent did, in a newer log, and the key stays a quarantine from then on.
#[tokio::test]
async fn a_key_stays_while_a_newer_release_has_a_branch_that_may_need_it() {
    let b = Bucket::new(6, Faults::default());
    let log = node("one", &b).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let objects = b.objects();
    let mut keys = Vec::new();
    for n in 1..=2 {
        say(&t, &n.to_string()).await.unwrap();
        keys.push(t.new_key("table"));
        objects.put(&keys[n - 1], bytes("rows")).await.unwrap();
        if n == 2 {
            log.branch("kv/a", "kv/b", At::Now, Duration::ZERO).await.unwrap();
        }
        t.advance(state(n as u64, &[&keys[n - 1]])).await.unwrap();
    }
    t.close().await.unwrap();
    log.flush().await.unwrap();
    let known = objects.get(&manifest_of("kv/b")).await.unwrap().unwrap();
    rewrite(&b, "kv/b", newer).await;
    let done = collect(&log).await;
    assert!(done.held.is_empty() && done.newer.iter().any(|n| n.starts_with("kv/b: ")), "{done:?}");
    assert!(objects.get(&keys[0]).await.unwrap().is_some(), "nobody who can be read needs it, but the branch may");
    // And it goes once it is known that nobody does.
    objects.put(&manifest_of("kv/b"), known).await.unwrap();
    log.delete("kv/b").await.unwrap();
    log.flush().await.unwrap();
    collect(&log).await;
    assert!(objects.get(&keys[0]).await.unwrap().is_none() && objects.get(&keys[1]).await.unwrap().is_some());
}
