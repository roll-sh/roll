//! `Log::open_claiming` where it could go wrong: several at once, one that dies halfway, one that gets no answer.
//! Time is virtual.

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

/// Several nodes believe that they take the tenant over. All that get it have what was acknowledged, one can
/// write, and nobody goes on trying for long.
#[tokio::test(start_paused = true)]
async fn of_several_that_claim_at_once_one_can_write() {
    for (seed, before) in (0..40).map(|s| (s, s % 5)) {
        let b = slow_storage(seed);
        let old = node("old", b.objects()).await;
        old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
        let t = old.open("kv/a").await.unwrap().tenant;
        let mut all = Vec::new();
        for i in 0..before {
            all.push(i.to_string());
            say(&t, &i.to_string()).await.unwrap();
        }
        let mut nodes = Vec::new();
        for i in 0..3 {
            nodes.push(node(&format!("n{i}"), b.another().objects()).await);
        }
        let began = tokio::time::Instant::now();
        let opened = futures::future::join_all(nodes.iter().map(|n| n.open_claiming("kv/a", true, |_| {}))).await;
        assert!(began.elapsed() < Duration::from_secs(2), "seed {seed}: {:?}", began.elapsed());
        let mut tenants = Vec::new();
        for o in opened {
            match o {
                Ok(mut o) => {
                    assert_eq!(texts(&mut o).await, all, "seed {seed}");
                    tenants.push(o.tenant);
                }
                Err(e) => assert!(matches!(e, Error::Fenced(_)), "seed {seed}: {e:?}"),
            }
        }
        assert!(matches!(say(&t, "old").await, Err(Error::Fenced(_))), "seed {seed}");
        let said = futures::future::join_all(tenants.iter().map(|t| say(t, "new"))).await;
        assert_eq!(said.iter().filter(|r| r.is_ok()).count(), 1, "seed {seed}: {said:?}");
        all.push("new".into());
        assert_eq!(texts(&mut old.open("kv/a").await.unwrap()).await, all, "seed {seed}");
    }
}

/// The claim is stored, and the node dies before its fence is. The owner before goes on in its log until
/// somebody else takes the tenant, who has all of it.
#[tokio::test(start_paused = true)]
async fn a_claimer_that_dies_halfway_loses_nothing() {
    let b = slow_storage(1);
    let (old, next) = (node("old", b.objects()).await, node("next", b.objects()).await);
    old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let t = old.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await.unwrap();
    }
    let dies = b.another();
    let half = node("half", dies.objects()).await;
    let manifest = async || b.objects().get("dblog/t/kv/a/manifest.json").await.unwrap().unwrap();
    let before = manifest().await;
    dies.hold(Some("dblog/seg/"));
    let claiming = tokio::spawn(async move { half.open_claiming("kv/a", true, |_| {}).await.map(drop) });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_ne!(manifest().await, before, "the claim is stored");
    dies.die();
    claiming.abort();
    say(&t, "e").await.expect("nothing in its log says that it isn't the owner");
    let mut o = next.open_claiming("kv/a", true, |_| {}).await.unwrap();
    assert_eq!(texts(&mut o).await, ["a", "b", "c", "d", "e"]);
    assert!(matches!(say(&t, "f").await, Err(Error::Fenced(_))));
    say(&o.tenant, "g").await.unwrap();
    assert_eq!(texts(&mut old.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d", "e", "g"]);
}

/// The claim gets no answer and is given up, and arrives later. If the owner wrote meanwhile it changes nothing;
/// if not, the owner is refused. What was acknowledged is there, and nothing else.
#[tokio::test(start_paused = true)]
async fn a_claim_that_arrives_after_it_was_given_up_loses_nothing() {
    for (before, writes) in [(0, false), (1, false), (1, true), (5, false), (5, true)] {
        let b = slow_storage(before);
        let slow = b.another();
        let (old, two) = (node("old", b.objects()).await, node("two", slow.late()).await);
        old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
        let t = old.open("kv/a").await.unwrap().tenant;
        let mut all = Vec::new();
        for i in 0..before {
            all.push(i.to_string());
            say(&t, &i.to_string()).await.unwrap();
        }
        slow.hold(Some("/manifest.json"));
        assert!(matches!(two.open_claiming("kv/a", true, |_| {}).await, Err(Error::Storage(_))));
        if writes {
            t.advance(state(0, &[])).await.unwrap();
        }
        slow.hold(None);
        tokio::time::sleep(Duration::from_secs(10)).await;
        for i in 0..3 {
            match say(&t, &format!("on {i}")).await {
                Ok(_) => all.push(format!("on {i}")),
                Err(e) => assert!(matches!(e, Error::Fenced(_)) && !writes, "{before} {writes}: {e:?}"),
            }
        }
        assert!(!writes || all.len() as u64 == before + 3);
        assert_eq!(texts(&mut old.open("kv/a").await.unwrap()).await, all, "{before} {writes}");
    }
}

/// The same with fences from several nodes: each ends, and the owner before is refused.
#[tokio::test(start_paused = true)]
async fn several_nodes_that_fence_at_once_all_end() {
    for (seed, before) in (0..20).map(|s| (s, s % 5)) {
        let b = slow_storage(seed);
        let old = node("old", b.objects()).await;
        old.create("kv/a", state(0, &[]), HOUR).await.unwrap();
        let t = old.open("kv/a").await.unwrap().tenant;
        for i in 0..before {
            say(&t, &i.to_string()).await.unwrap();
        }
        let (x, y) = (node("x", b.another().objects()).await, node("y", b.another().objects()).await);
        let (x, y) = futures::join!(x.fence("kv/a"), y.fence("kv/a"));
        x.and(y).unwrap();
        assert!(matches!(say(&t, "old").await, Err(Error::Fenced(_))), "seed {seed}");
        assert_eq!(texts(&mut old.open("kv/a").await.unwrap()).await.len() as u64, before, "seed {seed}");
    }
}
