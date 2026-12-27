//! Review rv-log (90e68479f5): a node takes back a tenant whose manifest still names its own live log, while
//! another node's claim is halfway. That one's fence arrives in the log late, with an older epoch than the owner's
//! who writes there. Time is virtual.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const HOUR: Duration = Duration::from_secs(3600);

async fn node(name: &str, objects: pg_storage::Objects) -> Arc<Log> {
    Log::start(name, objects, quick()).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Result<Lsn> {
    let lsn = t.append(&[what.as_bytes()])?;
    t.durable(lsn).await.map(|()| lsn)
}

fn slow_storage(seed: u64) -> Arc<Bucket> {
    Bucket::new(seed, Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(10), ..Default::default() })
}

/// The fence arrives after so many commits of the owner's: before it names its log again, and after.
#[tokio::test(start_paused = true)]
async fn a_fence_of_a_claimer_that_was_overtaken_costs_the_owner_nothing() {
    for (claim, commits) in [true, false].into_iter().flat_map(|c| (0..7).map(move |n| (c, n))) {
        let at = format!("claim {claim}, {commits} commits before the fence");
        let b = slow_storage(commits);
        let ours = node("ours", b.objects()).await;
        ours.create("kv/a", state(0, &[]), HOUR).await.unwrap();
        ours.create("kv/busy", state(0, &[]), HOUR).await.unwrap();
        let old = ours.open("kv/a").await.unwrap().tenant;
        let busy = ours.open("kv/busy").await.unwrap().tenant;
        let mut all = Vec::new();
        for s in ["a", "b", "c", "d", "e"] {
            say(&old, s).await.unwrap();
            say(&busy, s).await.unwrap();
            all.push(s.to_string());
        }
        let slow = b.another();
        let other = node("other", slow.objects()).await;
        slow.hold(Some("dblog/seg/"));
        let theirs = tokio::spawn({
            let other = other.clone();
            async move { other.open_claiming("kv/a", true, |_| {}).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!theirs.is_finished(), "{at}: its fence waits");

        let mut o = ours.open_claiming("kv/a", claim, |_| {}).await.unwrap();
        assert_eq!(texts(&mut o).await, all, "{at}");
        let t = o.tenant;
        for i in 0..commits {
            say(&t, &format!("before {i}")).await.unwrap_or_else(|e| panic!("{at}: {e:?}"));
            all.push(format!("before {i}"));
        }
        let segments = async || {
            let all = b.objects().list("dblog/seg/").await.unwrap();
            (all.iter().filter(|o| o.0.contains("/ours.")).count(), all.len())
        };
        // What the open noted for the collector goes into a segment of its own, a moment later.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let there = segments().await;
        slow.hold(None);
        let theirs = theirs.await.unwrap();
        let now = segments().await;
        println!("{at}: segments of our log and all, before {there:?}, after {now:?}; their open: {:?}", theirs.as_ref().map(|_| "opened"));
        assert_eq!(now.0, there.0 + 1, "{at}: the fence is in our log");
        if claim || commits > 0 {
            assert!(matches!(theirs, Err(Error::Fenced(_))), "{at}: {:?}", theirs.map(|_| "opened"));
        }
        // Both write to the log the fence is in.
        for i in 0..5 {
            say(&t, &format!("after {i}")).await.unwrap_or_else(|e| panic!("{at}: {e:?}"));
            all.push(format!("after {i}"));
            say(&busy, "on").await.unwrap();
        }
        assert!(say(&old, "old").await.is_err(), "{at}");
        if let Ok(o) = theirs {
            assert!(matches!(say(&o.tenant, "theirs").await, Err(Error::Fenced(_))), "{at}");
        }
        let next = node("next", b.objects()).await;
        assert_eq!(texts(&mut next.open_claiming("kv/a", true, |_| {}).await.unwrap()).await, all, "{at}");
        assert!(matches!(say(&t, "late").await, Err(Error::Fenced(_))), "{at}");
    }
}

/// `fence` says that whoever had the tenant is refused, also when it was overtaken itself. So it may not say so when its
/// own fence isn't stored: another node has claimed the tenant meanwhile, and that one's fence isn't there yet either.
#[tokio::test(start_paused = true)]
async fn a_fence_that_was_overtaken_and_is_not_stored_is_not_done() {
    let b = slow_storage(1);
    let old = node("old", b.objects()).await;
    old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let t = old.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await.unwrap();
    }
    let manifest = async || b.objects().get("dblog/t/kv/a/manifest.json").await.unwrap().unwrap();
    let (first, second) = (b.another(), b.another());
    let (one, two) = (node("one", first.objects()).await, node("two", second.objects()).await);
    first.hold(Some("dblog/seg/"));
    second.hold(Some("dblog/seg/"));
    let before = manifest().await;
    let fence = tokio::spawn(async move { one.fence("kv/a").await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let fenced = manifest().await;
    assert_ne!(fenced, before, "its claim is stored");
    let claim = tokio::spawn(async move { two.open_claiming("kv/a", true, |_| {}).await.map(drop) });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_ne!(manifest().await, fenced, "and the other one's");
    first.hangs.store(1000, std::sync::atomic::Ordering::Relaxed);
    first.hold(None);
    let fence = fence.await.unwrap();
    assert!(!claim.is_finished());
    let said = say(&t, "e").await;
    println!("the fence: {fence:?}; then the owner before: {said:?}");
    assert!(said.is_ok(), "no fence is in its log yet");
    assert!(fence.is_err(), "it said that the owner before is refused, who has committed since");
    second.hold(None);
    claim.await.unwrap().unwrap();
    assert!(matches!(say(&t, "f").await, Err(Error::Fenced(_))));
    assert_eq!(texts(&mut old.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

/// Deleted while somebody claims it: refused somehow, and gone the next time.
#[tokio::test(start_paused = true)]
async fn a_tenant_that_is_deleted_while_it_is_claimed_is_gone() {
    let b = slow_storage(1);
    let old = node("old", b.objects()).await;
    old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let t = old.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await.unwrap();
    }
    let slow = b.another();
    let two = node("two", slow.objects()).await;
    slow.hold(Some("dblog/seg/"));
    let claim = tokio::spawn({
        let two = two.clone();
        async move { two.open_claiming("kv/a", true, |_| {}).await.map(drop) }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    old.delete("kv/a").await.unwrap();
    slow.hold(None);
    let first = claim.await.unwrap();
    println!("the claim it was deleted under: {first:?}");
    assert!(matches!(first, Err(Error::Fenced(_) | Error::NotFound(_))));
    assert!(matches!(two.open_claiming("kv/a", true, |_| {}).await, Err(Error::NotFound(_))));
}
