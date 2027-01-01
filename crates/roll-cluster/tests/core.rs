//! The state machine on the in-process backend (the same on every backend, so tested once):
//! rebalancing to a joining node with a guard holding one key back, the handoff timeout,
//! singletons, retiring and idle keys, leaving, and a short outage costing nothing.

mod common;

use roll_cluster::backend::{Backend, Confirmed, Given, Holder, LeaseState, Member, Registration, Timing};
use roll_cluster::{Cluster, Ownership, Route, placement};
use common::*;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

struct Lease {
    node: String,
    epoch: i64,
}

fn rec(n: &Cluster, k: &str) -> Option<Lease> {
    record(n, k).map(|(node, epoch)| Lease { node, epoch })
}

/// A node that drains hands its keys over at once, and leaves once the answers it still sends are sent, or a handoff's time is over.
#[test]
fn a_node_that_drains_stays_until_its_answers_are_sent() {
    use axum::body::{Body, HttpBody};
    let env = Env::new(Kind::Memory, "sending").unwrap();
    for (id, patience, is_read) in [("a", 60, true), ("b", 2, false)] {
        let mut cfg = env.config(id);
        cfg.handoff_timeout = Duration::from_secs(patience);
        let node = env.join_with(cfg);
        // (The node before it may just have left.)
        assert!(eventually(Duration::from_secs(10), || matches!(node.route("k").unwrap(), Route::Local(_))));
        let answer = node.guard("k").unwrap().let_go().until_sent(axum::response::Response::new(Body::from("abc")));
        assert_eq!(answer.body().size_hint().exact(), Some(3), "its length is still known");
        rt().block_on(async {
            let drain = tokio::spawn({
                let node = node.clone();
                async move { node.drain(Duration::from_secs(60)).await }
            });
            let began = Instant::now();
            while node.owns("k") {
                assert!(began.elapsed() < Duration::from_secs(10), "its key waits for the answer");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!drain.is_finished(), "it left with an answer to send");
            let unread = if is_read {
                assert_eq!(axum::body::to_bytes(answer.into_body(), 10).await.unwrap(), "abc");
                None
            } else {
                Some(answer)
            };
            tokio::time::timeout(Duration::from_secs(10), drain).await.expect("it leaves").unwrap();
            drop(unread);
        });
    }
}

/// A node that drains is alive to the others for as long as it carries connections ([`Cluster::stay`]), and gone soon after.
#[test]
fn a_node_that_carries_connections_is_known_until_they_end() {
    let env = Env::new(Kind::Memory, "carrying").unwrap();
    let (mut cfg, url) = (env.config("a"), "http://127.0.0.1:19");
    cfg.advertise_url = url.into();
    let (a, b) = (env.join_with(cfg), env.join("b"));
    assert!(eventually(Duration::from_secs(10), || b.is_alive(url)));
    let stay = a.stay();
    rt().block_on(async {
        let drain = tokio::spawn({
            let a = a.clone();
            async move { a.drain(Duration::from_secs(60)).await }
        });
        tokio::time::timeout(Duration::from_secs(10), a.handed_over()).await.expect("it holds nothing any more");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!drain.is_finished() && b.is_alive(url), "it left under a connection");
        drop(stay);
        tokio::time::timeout(Duration::from_secs(10), drain).await.expect("it leaves").unwrap();
    });
    assert!(eventually(Duration::from_secs(10), || !b.is_alive(url)), "it is still there");
}

/// A node that drains has handed its keys over once others can take them, however long giving them back takes.
#[test]
fn keys_are_handed_over_once_they_are_given_back() {
    let env = Env::new(Kind::Memory, "given").unwrap();
    let a = Cluster::join(Box::new(Counts(env.backend(), Default::default(), Duration::from_millis(500))), env.config("a")).unwrap();
    for i in 0..3 {
        assert!(matches!(a.route(&format!("given:{i}")), Ok(Route::Local(_))));
    }
    let b = env.join("b");
    rt().block_on(async {
        let drain = tokio::spawn({
            let a = a.clone();
            async move { a.drain(Duration::from_secs(60)).await }
        });
        tokio::time::timeout(Duration::from_secs(20), a.handed_over()).await.expect("it holds nothing any more");
        for i in 0..3 {
            assert!(matches!(b.route(&format!("given:{i}")), Ok(Route::Local(_))), "key {i} can't be taken yet");
        }
        tokio::time::timeout(Duration::from_secs(20), drain).await.expect("it leaves").unwrap();
    });
}

/// A key that's being handed off is still this node's while a guard is on it, for longer than one lease, and nobody else takes it. It's
/// lost at once when it can't be renewed, handing off or not.
#[test]
fn a_key_that_is_handed_off_is_held_until_it_is_let_go() {
    for backend_goes in [false, true] {
        let env = Env::new(Kind::Memory, "held").unwrap();
        let mut cfg = env.config("a");
        cfg.handoff_timeout = Duration::from_secs(60);
        let lease = cfg.lease_ttl;
        let (a, b) = (env.join_with(cfg), env.join("b"));
        assert!(eventually(Duration::from_secs(10), || a.nodes().len() == 2 && b.nodes().len() == 2));
        let key = (0..).map(|i| format!("k{i}")).find(|k| a.preferred(k).is_some_and(|n| n.id == "a")).unwrap();
        assert!(eventually(Duration::from_secs(10), || matches!(a.route(&key).unwrap(), Route::Local(_))));
        let guard = a.guard(&key).unwrap();
        assert!(guard.is_valid() && guard.is_held());
        a.handoff(&key);
        assert!(!guard.is_valid() && guard.is_held(), "no new work, but still ours");
        if backend_goes {
            a.fault_db(true);
            assert!(eventually(lease * 2, || !guard.is_held()), "held without being renewed");
            a.fault_db(false);
            continue;
        }
        std::thread::sleep(lease * 2);
        assert!(guard.is_held() && !b.owns(&key) && rec(&b, &key).unwrap().node == "a", "it's renewed until it's let go");
    }
}

/// A joining node gets the keys it's now preferred for by handoff, a few per round, never
/// owned by two nodes at once; a guard held on one key holds that key back until it's dropped.
#[test]
fn a_joining_node_gets_its_keys_by_handoff_and_a_guard_holds_one_back() {
    let env = Env::new(Kind::Memory, "join").unwrap();
    let cfg = |id: &str| {
        let mut c = env.config(id);
        c.handoff_timeout = Duration::from_secs(60);
        c
    };
    let a = env.join_with(cfg("a"));
    let keys: Vec<String> = (0..40).map(|i| format!("repo_{i:02}")).collect();
    for k in &keys {
        assert!(matches!(a.route(k).unwrap(), Route::Local(_)));
    }
    let had: std::collections::HashMap<String, i64> = keys.iter().map(|k| (k.clone(), a.epoch(k).unwrap())).collect();
    let (to_b, stay): (Vec<String>, Vec<String>) = keys.iter().cloned().partition(|k| placement::rendezvous(k, ["a", "b"]) == Some("b"));
    assert!(to_b.len() >= 8 && stay.len() >= 8, "{} / {}", to_b.len(), stay.len());
    let held = to_b[0].clone();
    let guard = a.guard(&held).unwrap();
    let ending = guard.ending();
    let mut a_events = a.subscribe_ownership();
    assert_eq!(drain_events(&mut a_events).len(), keys.len(), "subscribing replays what's held");

    let b = env.join_with(cfg("b"));
    let mut b_events = b.subscribe_ownership();
    let rest = &to_b[1..];
    let moved = eventually(Duration::from_secs(20), || {
        for k in &keys {
            // b first: keys only move from a to b here, so both true means a real overlap.
            let on_b = b.owns(k);
            let on_a = a.owns(k);
            assert!(!(on_a && on_b), "{k} owned by a and b at once");
        }
        rest.iter().all(|k| b.owns(k))
    });
    assert!(moved, "not every key moved to b");

    // The guarded key is still a's, being handed off: no new guards, b forwards to a.
    assert!(a.owns(&held));
    assert!(guard.is_ending() && !guard.is_valid());
    assert!(matches!(a.route(&held).unwrap(), Route::Unavailable { .. }));
    assert!(a.guard(&held).is_none());
    assert!(matches!(b.route(&held).unwrap(), Route::Forward(n) if n.id == "a"));
    rt().block_on(async { tokio::time::timeout(Duration::from_secs(1), ending).await }).expect("the guard's ending future resolves");
    assert_eq!(rec(&a, &held).unwrap().node, "a");

    let t = Instant::now();
    drop(guard);
    assert!(eventually(Duration::from_secs(5), || b.owns(&held)), "the key never moved after its guard was dropped");
    eprintln!("moved {:?} after the guard was dropped", t.elapsed());
    assert!(!a.owns(&held));

    for k in &stay {
        assert!(a.owns(k), "{k} should have stayed");
        assert_eq!(rec(&a, k).unwrap().epoch, had[k]);
    }
    let mut lost: Vec<String> = drain_events(&mut a_events)
        .into_iter()
        .map(|e| match e {
            Ownership::Lost { key } => key,
            e => panic!("a: unexpected {e:?}"),
        })
        .collect();
    lost.sort();
    assert_eq!(lost, to_b);
    let mut got: Vec<(String, i64)> = drain_events(&mut b_events)
        .into_iter()
        .map(|e| match e {
            Ownership::Acquired { key, epoch } => (key, epoch),
            e => panic!("b: unexpected {e:?}"),
        })
        .collect();
    got.sort();
    assert_eq!(got.iter().map(|(k, _)| k).collect::<Vec<_>>(), to_b.iter().collect::<Vec<_>>());
    assert!(got.iter().all(|(k, epoch)| *epoch > had[k]), "{had:?}, {got:?}");
}

/// A guard that's never dropped holds a handoff back for `handoff_timeout`, not forever.
#[test]
fn a_handoff_goes_ahead_after_its_timeout() {
    let env = Env::new(Kind::Memory, "hotimeout").unwrap();
    let timeout = Duration::from_millis(800) * env.scale();
    let cfg = |id: &str| {
        let mut c = env.config(id);
        c.handoff_timeout = timeout;
        c
    };
    let a = env.join_with(cfg("a"));
    let key = key_for(&["a", "b"], "b", "repo");
    assert!(matches!(a.route(&key).unwrap(), Route::Local(_)));
    let guard = a.guard(&key).unwrap();
    let b = env.join_with(cfg("b"));
    assert!(eventually(Duration::from_secs(5), || guard.is_ending()), "the handoff never started");
    let started = Instant::now();
    assert!(eventually(Duration::from_secs(10), || b.owns(&key)));
    let waited = started.elapsed();
    assert!(waited + Duration::from_millis(100) >= timeout, "moved after {waited:?}, before the timeout");
    assert!(!a.owns(&key) && !guard.is_valid());
    drop(guard);
    assert!(b.owns(&key));
}

/// Work the next owner redoes (`while_owner_yielding`) stops when its key starts being handed
/// off: the key moves at once, not after `handoff_timeout`, and no handoff counts as failed.
#[test]
fn yielding_work_stops_at_a_handoff_and_fails_none() {
    let env = Env::new(Kind::Memory, "yield").unwrap();
    let cfg = |id: &str| {
        let mut c = env.config(id);
        c.handoff_timeout = Duration::from_secs(60);
        c
    };
    let a = env.join_with(cfg("a"));
    let key = key_for(&["a", "b"], "b", "repo");
    assert!(matches!(a.route(&key).unwrap(), Route::Local(_)));
    let rt = rt();
    let work = rt.spawn({
        let (a, key) = (a.clone(), key.clone());
        async move { a.while_owner_yielding(&key, std::future::pending::<()>()).await }
    });
    let started = Instant::now();
    let b = env.join_with(cfg("b"));
    assert!(eventually(Duration::from_secs(10), || b.owns(&key)), "the key never moved");
    assert!(started.elapsed() < Duration::from_secs(30), "waited for the work: {:?}", started.elapsed());
    assert_eq!(rt.block_on(work).unwrap(), None, "the work stopped, it didn't finish");
    let s = a.stats();
    assert_eq!((s.handoffs, s.handoff_failures), (1, 0), "{s:?}");
}

/// Work that usually takes a moment gets a part of a handoff's time to end, and is dropped then: that handoff didn't fail.
#[test]
fn work_that_takes_too_long_is_dropped_within_a_handoff() {
    let env = Env::new(Kind::Memory, "brief").unwrap();
    let a = env.join_with({
        let mut c = env.config("a");
        c.handoff_timeout = Duration::from_secs(9);
        c
    });
    let rt = rt();
    for (takes, ends) in [(Duration::from_millis(500), true), (Duration::from_secs(600), false)] {
        let key = format!("brief:{ends}");
        assert!(matches!(a.route(&key).unwrap(), Route::Local(_)));
        let (c, k) = (a.clone(), key.clone());
        let (tx, began) = std::sync::mpsc::channel();
        let work = rt.spawn(async move {
            let g = c.guard(&k).unwrap();
            tx.send(()).unwrap();
            c.while_guarded_briefly(&g, tokio::time::sleep(takes)).await
        });
        began.recv().unwrap();
        assert!(a.handoff(&key));
        assert_eq!(rt.block_on(work).unwrap().is_some(), ends);
    }
    assert!(eventually(Duration::from_secs(10), || a.stats().handoffs == 2));
    assert_eq!(a.stats().handoff_failures, 0);
}

/// A singleton has one holder at a time, the preferred node, and moves when it dies.
#[test]
fn a_singleton_has_one_holder_and_moves_when_it_dies() {
    let env = Env::new(Kind::Memory, "singleton").unwrap();
    let ids = ["a", "b", "c"];
    let nodes: Vec<Arc<Cluster>> = ids.iter().map(|id| env.join(id)).collect();
    converge(&nodes);
    // Per node: runs of consecutive `true` answers, as (first, last) sample times.
    type Runs = Vec<Vec<(Instant, Instant)>>;
    let runs: Arc<Mutex<Runs>> = Arc::new(Mutex::new(vec![Vec::new(); 3]));
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Vec<_> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let (n, runs, stop) = (n.clone(), runs.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut was = false;
                while !stop.load(Ordering::SeqCst) {
                    let mine = n.singleton("lander");
                    let t = Instant::now();
                    let mut r = runs.lock();
                    match (was, mine) {
                        (false, true) => r[i].push((t, t)),
                        (true, true) => r[i].last_mut().unwrap().1 = t,
                        _ => {}
                    }
                    drop(r);
                    was = mine;
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        })
        .collect();
    let key = "singleton:lander";
    let holders = || nodes.iter().filter(|n| n.owns(key)).count();
    assert!(eventually(Duration::from_secs(3), || holders() == 1));
    let first = placement::rendezvous(key, ids).unwrap();
    std::thread::sleep(nodes[0].config().rebalance_every * 3);
    assert_eq!(holders(), 1);
    let holder = nodes.iter().position(|n| n.owns(key)).unwrap();
    assert_eq!(ids[holder], first, "the preferred node holds it");

    nodes[holder].fault_kill();
    let rest: Vec<&str> = ids.iter().copied().filter(|id| *id != first).collect();
    let second = placement::rendezvous(key, rest.iter().copied()).unwrap();
    assert!(eventually(Duration::from_secs(8), || nodes.iter().any(|n| n.node_id() == second && n.owns(key))), "it never moved");
    std::thread::sleep(Duration::from_millis(200));
    stop.store(true, Ordering::SeqCst);
    for t in threads {
        t.join().unwrap();
    }
    let runs = runs.lock();
    let all: Vec<(usize, (Instant, Instant))> = runs.iter().enumerate().flat_map(|(i, r)| r.iter().map(move |x| (i, *x))).collect();
    for (i, x) in &all {
        for (j, y) in &all {
            if i != j {
                assert!(x.1 < y.0 || y.1 < x.0, "{} and {} both held it: {x:?} {y:?}", ids[*i], ids[*j]);
            }
        }
    }
    assert!(runs[holder].len() == 1 && runs[ids.iter().position(|id| *id == second).unwrap()].len() == 1, "{runs:?}");
}

/// Retiring a key (its repo was deleted) waits for the guard in flight, emits `Lost` and deletes
/// the lease row: no sweep takes it back, and it's acquired again only when it's asked for.
#[test]
fn a_retired_key_loses_its_lease_row_and_comes_back_only_on_demand() {
    let env = Env::new(Kind::Memory, "retire").unwrap();
    let a = env.join("a");
    let b = env.join("b");
    converge(&[a.clone(), b.clone()]);
    let k = key_for(&["a", "b"], "a", "repo");
    assert!(matches!(a.route(&k).unwrap(), Route::Local(_)));
    let mut events = a.subscribe_ownership();
    let _ = drain_events(&mut events);
    let guard = a.guard(&k).unwrap();
    assert!(a.retire(&k));
    // The guard holds it back; no new guards meanwhile.
    std::thread::sleep(Duration::from_millis(300));
    assert!(rec(&a, &k).is_some() && a.guard(&k).is_none());
    drop(guard);
    assert!(eventually(Duration::from_secs(5), || rec(&a, &k).is_none()), "the row is deleted");
    assert_eq!(drain_events(&mut events), vec![Ownership::Lost { key: k.clone() }]);
    // Several sweeps later nobody has it.
    std::thread::sleep(env.config("x").sweep_every * 5);
    assert!(rec(&a, &k).is_none() && !a.owns(&k) && !b.owns(&k));
    // A request brings it back (on its preferred node).
    assert!(matches!(a.route(&k).unwrap(), Route::Local(_)));
    assert_eq!(rec(&a, &k).unwrap().node, "a");
}

/// An idle key is given up (row deleted) only once nothing was granted for it for the idle time
/// and the caller's check agrees; a guard in flight or a recent one keeps it, and a key given up
/// is taken again by the next request.
#[test]
fn idle_keys_are_released_and_reacquired_on_demand() {
    let env = Env::new(Kind::Memory, "idle").unwrap();
    let a = env.join("a");
    let keys = keys_for(&["a"], "a", "repo", 3);
    for k in &keys {
        assert!(matches!(a.route(k).unwrap(), Route::Local(_)));
    }
    let idle = Duration::from_millis(400);
    assert!(a.idle(idle).is_empty(), "just used");
    let busy = a.guard(&keys[0]).unwrap();
    std::thread::sleep(idle + Duration::from_millis(100));
    // keys[0] has a guard in flight: not idle. keys[1]: the check says there's work left.
    assert_eq!(a.idle(idle), vec![keys[1].clone(), keys[2].clone()]);
    assert!(!a.release_if_idle(&keys[0], idle, || true));
    let mut no_guard = false;
    assert!(!a.release_if_idle(&keys[1], idle, || {
        // No guard while it looks: nothing new can start.
        no_guard = a.guard(&keys[1]).is_none();
        false
    }));
    assert!(no_guard && a.guard(&keys[1]).is_some(), "no guard while it looked; kept, and usable again");
    // The guard just granted and dropped counts as use.
    assert!(!a.release_if_idle(&keys[1], idle, || true));
    let (epoch, tenure) = (a.epoch(&keys[2]).unwrap(), a.tenure(&keys[2]).unwrap());
    assert!(a.release_if_idle(&keys[2], idle, || true));
    assert!(eventually(Duration::from_secs(5), || rec(&a, &keys[2]).is_none() && !a.owns(&keys[2])), "given up");
    assert!(rec(&a, &keys[0]).is_some() && rec(&a, &keys[1]).is_some());
    drop(busy);
    // On demand again, with a new tenure.
    let before = rec(&a, &keys[0]).unwrap().epoch;
    assert!(matches!(a.route(&keys[2]).unwrap(), Route::Local(_)));
    assert!(a.owns(&keys[2]) && rec(&a, &keys[2]).is_some());
    // Anybody may have had it in between: it has another tenure, and a higher epoch.
    assert!(a.epoch(&keys[2]).unwrap() > epoch && a.tenure(&keys[2]).unwrap() != tenure);
    let guard = a.guard(&keys[2]).unwrap();
    assert_eq!(guard.tenure(), a.tenure(&keys[2]).unwrap());
    // Given up as idle, nobody has anything left to do for it, until its holder says that it may have itself.
    assert!(guard.unheld());
    a.unsettle(&keys[2]);
    assert!(!guard.unheld());
    guard.settle();
    assert_eq!(a.unheld(&keys[2]), Some(true));
    assert_eq!(rec(&a, &keys[0]).unwrap().epoch, before);
}

/// A short outage (shorter than the margin) costs nothing: no `Lost`, the key stays.
#[test]
fn a_blip_shorter_than_the_lease_margin_loses_nothing() {
    let env = Env::new(Kind::Memory, "blip").unwrap();
    let a = env.join("a");
    let mut events = a.subscribe_ownership();
    assert!(a.acquire("k").unwrap().is_some());
    std::thread::sleep(a.config().renew_every * 2);
    let _ = drain_events(&mut events);
    a.fault_db(true);
    std::thread::sleep(Duration::from_millis(300));
    a.fault_db(false);
    let until = Instant::now() + a.config().lease_ttl;
    while Instant::now() < until {
        assert!(a.owns("k"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(drain_events(&mut events).is_empty());
}

/// Leaving gives everything up at once: `Lost`, and released leases the others take within a
/// sweep or two rather than after they'd have expired.
#[test]
fn leaving_releases_everything() {
    let env = Env::new(Kind::Memory, "leave").unwrap();
    let a = env.join("a");
    let b = env.join("b");
    converge(&[a.clone(), b.clone()]);
    let mut events = a.subscribe_ownership();
    let keys: Vec<String> = keys_for(&["a", "b"], "a", "repo", 5);
    for k in &keys {
        assert!(matches!(a.route(k).unwrap(), Route::Local(_)));
    }
    let _ = drain_events(&mut events);
    drop(a);
    let lost: Vec<Ownership> = drain_events(&mut events);
    assert_eq!(lost.len(), keys.len());
    assert!(lost.iter().all(|e| matches!(e, Ownership::Lost { .. })));
    let t = Instant::now();
    assert!(eventually(Duration::from_secs(3), || keys.iter().all(|k| b.owns(k))));
    assert!(t.elapsed() < b.config().lease_ttl, "released keys were taken before they'd have expired: {:?}", t.elapsed());
    assert_eq!(b.nodes().len(), 1);
}

/// Connections passed on to a node that dies without a word: they end once the cluster has given it up, though nothing is
/// said on them and nothing closes them. Those to a node that is there go on, also if it left the cluster in order: it
/// carries what it has until it ends.
#[test]
fn a_connection_to_a_node_that_is_gone_ends() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let env = Env::new(Kind::Memory, "attached").unwrap();
    let at = |id: &str| format!("http://{id}.test:7070");
    let join = |id: &str| {
        let mut c = env.config(id);
        c.advertise_url = at(id);
        env.join_with(c)
    };
    let (a, b, c) = (join("a"), join("b"), join("c"));
    // One that answers at its address.
    let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let left_at = format!("http://{}", door.local_addr().unwrap());
    let left = {
        let mut c = env.config("left");
        c.advertise_url = left_at.clone();
        env.join_with(c)
    };
    std::thread::spawn(move || {
        for s in door.incoming() {
            use std::io::{Read, Write};
            let mut s = s.unwrap();
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        }
    });
    assert!(eventually(Duration::from_secs(20), || a.nodes().len() == 4), "they never saw each other");
    rt().block_on(async {
        // (Their other ends stay open.)
        let ((to_b, mut b_end), (to_b_too, _b_end_too), (to_c, mut c_end)) = (tokio::io::duplex(64), tokio::io::duplex(64), tokio::io::duplex(64));
        let (mut to_b, mut to_b_too, mut to_c) = (a.attach(&at("b"), to_b), a.attach(&at("b"), to_b_too), a.attach(&at("c"), to_c));
        // Longer than it takes to give one up.
        let cfg = a.config();
        let given_up = cfg.lease_ttl + cfg.heartbeat * 3;
        let mut one = [0];
        assert!(tokio::time::timeout(given_up, to_b.read(&mut one)).await.is_err(), "b is there");
        to_b.write_all(b"x").await.unwrap();
        b_end.read_exact(&mut one).await.unwrap();

        b.fault_kill();
        b_end.write_all(b"y").await.unwrap();
        to_b.read_exact(&mut one).await.expect("what came before is read");
        let began = Instant::now();
        let ends = async { tokio::join!(to_b.read(&mut one), to_b_too.read_u8()) };
        let (first, second) = tokio::time::timeout(given_up * 3, ends).await.expect("they end");
        assert!(first.is_err() && second.is_err());
        assert!(began.elapsed() >= cfg.node_ttl / 2, "a node that was just there isn't given up at once");
        assert!(to_b.write_all(b"x").await.is_err());

        let (to_left, mut left_end) = tokio::io::duplex(64);
        let mut to_left = a.attach(&left_at, to_left);
        left.leave();
        assert!(tokio::time::timeout(given_up * 2, to_left.read(&mut one)).await.is_err(), "it left, and still answers");
        assert!(!a.is_alive(&left_at));
        left_end.write_all(b"z").await.unwrap();
        to_left.read_exact(&mut one).await.unwrap();

        c_end.write_all(b"z").await.unwrap();
        to_c.read_exact(&mut one).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), to_c.read(&mut one)).await.is_err(), "c is there");
        drop(c);
    });
}

/// A node that is no member and leaves one question unanswered isn't gone: its machine may be busy for a moment. One that answers
/// none any more is.
#[test]
fn one_question_without_an_answer_doesnt_make_a_node_gone() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let env = Env::new(Kind::Memory, "one_question").unwrap();
    let a = env.join("a");
    rt().block_on(async {
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", door.local_addr().unwrap());
        let (asked, silent) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        tokio::spawn({
            let (asked, silent) = (asked.clone(), silent.clone());
            async move {
                let mut held = vec![];
                while let Ok((mut s, _)) = door.accept().await {
                    if asked.fetch_add(1, Ordering::SeqCst) == 0 || silent.load(Ordering::SeqCst) {
                        held.push(s);
                        continue;
                    }
                    let _ = s.read(&mut [0; 4096]).await;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
                }
            }
        });
        let (io, _other_end) = tokio::io::duplex(64);
        let mut io = a.attach(&url, io);
        let mut one = [0];
        assert!(tokio::time::timeout(Duration::from_secs(4), io.read(&mut one)).await.is_err(), "it answered again");
        assert!(asked.load(Ordering::SeqCst) > 2, "it was asked");
        silent.store(true, Ordering::SeqCst);
        assert!(tokio::time::timeout(Duration::from_secs(20), io.read(&mut one)).await.expect("it ends").is_err());
    });
}

/// A node's lease store, how often it was asked who holds something, and how long it takes to give leases back.
struct Counts(Box<dyn Backend>, Arc<AtomicUsize>, Duration);

impl Backend for Counts {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn join(&self, me: &Registration, t: Timing) -> roll_cluster::Result<()> {
        self.0.join(me, t)
    }
    fn heartbeat(&self, draining: bool) -> roll_cluster::Result<()> {
        self.0.heartbeat(draining)
    }
    fn members(&self) -> roll_cluster::Result<Vec<Member>> {
        self.0.members()
    }
    fn set_draining(&self, draining: bool) -> roll_cluster::Result<()> {
        self.0.set_draining(draining)
    }
    fn renew(&self) -> roll_cluster::Result<Confirmed> {
        self.0.renew()
    }
    fn acquire(&self, keys: &[String]) -> roll_cluster::Result<Confirmed> {
        self.0.acquire(keys)
    }
    fn release(&self, leases: &[(String, i64)]) -> roll_cluster::Result<Given> {
        std::thread::sleep(self.2);
        self.0.release(leases)
    }
    fn delete(&self, leases: &[(String, i64)]) -> roll_cluster::Result<Given> {
        self.0.delete(leases)
    }
    fn sweep(&self, page: usize) -> roll_cluster::Result<(Vec<String>, bool)> {
        self.0.sweep(page)
    }
    fn lookup(&self, key: &str) -> roll_cluster::Result<Holder> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.lookup(key)
    }
    fn leave(&self, released_all: bool) -> roll_cluster::Result<()> {
        self.0.leave(released_all)
    }
    fn cleanup(&self) -> roll_cluster::Result<()> {
        self.0.cleanup()
    }
    fn holder(&self, key: &str) -> roll_cluster::Result<Option<(String, i64)>> {
        self.0.holder(key)
    }
    fn state(&self, key: &str) -> roll_cluster::Result<Option<LeaseState>> {
        self.0.state(key)
    }
}

/// An owner dies with 500 connections waiting for it, each of which asks five times a second who has the key now: they share the
/// questions, however many they are, and all of them find the next owner.
#[test]
fn who_waits_for_a_dead_nodes_key_asks_together() {
    let env = Env::new(Kind::Memory, "together").unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let a = Cluster::join(Box::new(Counts(env.backend(), asked.clone(), Duration::ZERO)), env.config("a")).unwrap();
    let b = env.join("b");
    converge(&[a.clone(), b.clone()]);
    let key = key_for(&["a", "b"], "b", "together");
    assert!(eventually(Duration::from_secs(20), || matches!(b.route(&key), Ok(Route::Local(_)))));
    rt().block_on(async {
        assert!(matches!(a.route_async(&key).await, Ok(Route::Forward(n)) if n.id == "b"));
        b.fault_kill();
        let (before, began) = (asked.load(Ordering::Relaxed), Instant::now());
        let all: Vec<_> = (0..500).map(|_| tokio::spawn({
            let (a, key) = (a.clone(), key.clone());
            async move {
                let mut tries = 0;
                loop {
                    tries += 1;
                    match a.route_async(&key).await.unwrap() {
                        Route::Local(_) => return tries,
                        // Nobody answers there.
                        Route::Forward(_) => {
                            a.forget(&key);
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                        Route::Unavailable { retry_after } => tokio::time::sleep(retry_after.min(Duration::from_millis(200))).await,
                    }
                }
            }
        })).collect();
        let mut tries = 0;
        for one in all {
            tries += tokio::time::timeout(Duration::from_secs(20), one).await.expect("it finds the next owner").unwrap();
        }
        let (questions, took) = (asked.load(Ordering::Relaxed) - before, began.elapsed());
        println!("{questions} questions for {tries} tries of 500 in {took:?}");
        assert!(tries >= 1000, "they waited for it");
        assert!(questions as f64 <= 3.0 + took.as_secs_f64() * 10.0, "{questions} questions for {tries} tries in {took:?}");
    });
}

/// While an owner is looked for: what the client says meanwhile is kept, and when it leaves nobody looks any more.
#[test]
fn a_client_that_leaves_ends_the_search() {
    use tokio::io::AsyncWriteExt;
    rt().block_on(async {
        let (mut client, mut here) = tokio::io::duplex(64);
        let mut read = bytes::BytesMut::from(&b"first"[..]);
        let found = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            7
        };
        client.write_all(b" then").await.unwrap();
        assert_eq!(roll_cluster::while_client_is_there(&mut here, &mut read, found).await, Some(7));
        assert_eq!(&read[..], b"first then");

        drop(client);
        let began = Instant::now();
        assert_eq!(roll_cluster::while_client_is_there(&mut here, &mut read, std::future::pending::<()>()).await, None);
        assert!(began.elapsed() < Duration::from_secs(5));
    });
}
