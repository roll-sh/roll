//! The lease protocol on every backend (Memory, Postgres, DynamoDB), one suite run on each:
//! routing to one owner, two contenders racing, takeover after a node dies, self-fencing when
//! the backend is unreachable, handoff on drain, and a pinned node id waiting for its previous
//! incarnation.

mod common;

use common::*;
use roll_cluster::{Cluster, ClusterConfig, Error, LeaseState, Ownership, Route, placement};
use std::collections::HashMap;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

macro_rules! on_every_backend {
    ($($name:ident),* $(,)?) => {
        mod memory { $(#[test] fn $name() { super::$name(super::Kind::Memory) })* }
        mod postgres { $(#[test] fn $name() { super::$name(super::Kind::Postgres) })* }
        mod dynamodb { $(#[test] fn $name() { super::$name(super::Kind::DynamoDb) })* }
    };
}

on_every_backend!(
    every_node_routes_a_key_to_the_same_owner,
    exactly_one_contender_wins,
    a_dead_nodes_keys_move_to_their_preferred_live_node,
    a_node_cut_off_from_the_backend_fences_itself_first_and_recovers,
    draining_hands_everything_over,
    a_held_node_takes_nothing_until_it_serves,
    a_pinned_node_id_waits_for_its_previous_incarnation,
    a_number_is_higher_than_all_before_whatever_the_record_says,
    a_lease_without_a_number_costs_no_other,
    a_leases_state_says_whether_it_holds,
);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// Whichever node a request arrives at, it's routed to one owner: the preferred node, which
/// takes the key on first use; nothing moves while membership is stable.
fn every_node_routes_a_key_to_the_same_owner(kind: Kind) {
    let Some(env) = Env::new(kind, "route") else { return };
    let nodes = [env.join("a"), env.join("b"), env.join("c")];
    converge(&nodes);
    let keys: Vec<String> = (0..12).map(|i| format!("repo_{i}")).collect();
    let mut numbers = HashMap::new();
    for key in &keys {
        let want = placement::rendezvous(key, ["a", "b", "c"]).unwrap();
        // A node that isn't the owner points at the preferred node.
        let first = nodes.iter().find(|n| n.node_id() != want).unwrap();
        match first.route(key).unwrap() {
            Route::Forward(n) => assert_eq!(n.id, want),
            r => panic!("{key}: {r:?}"),
        }
        let owner = nodes.iter().find(|n| n.node_id() == want).unwrap();
        let Route::Local(first) = owner.route(key).unwrap() else { panic!("{key}: not its owner's") };
        assert!(is_new(first.epoch()), "{key}: {}", first.epoch());
        numbers.insert(key, first.epoch());
        for n in &nodes {
            match n.route(key).unwrap() {
                Route::Local(g) => assert_eq!((n.node_id(), g.epoch()), (want, first.epoch())),
                Route::Forward(o) => assert_eq!(o.id, want),
                r => panic!("{key}: {r:?}"),
            }
        }
    }
    std::thread::sleep(nodes[0].config().rebalance_every * 2);
    for key in &keys {
        let want = placement::rendezvous(key, ["a", "b", "c"]).unwrap();
        assert_eq!(record(&nodes[0], key), Some((want.to_string(), numbers[key])), "{key}");
        assert!(nodes.iter().all(|n| n.owns(key) == (n.node_id() == want)), "{key}");
    }
}

/// Contenders race for one key: exactly one wins each round, and the epoch goes up each
/// time the holder changes (not when the holder takes it again).
fn exactly_one_contender_wins(kind: Kind) {
    let Some(env) = Env::new(kind, "race") else { return };
    let quiet = |id: &str| {
        let mut c = env.config(id);
        // No sweeping or rebalancing: only the racers move the key.
        c.sweep_every = Duration::from_secs(60);
        c.rebalance_every = Duration::from_secs(60);
        env.join_with(c)
    };
    let nodes: Vec<Arc<Cluster>> = (0..4).map(|i| quiet(&format!("n{i}"))).collect();
    let mut alive: Vec<usize> = (0..4).collect();
    let mut last = 0;
    for round in 0..3 {
        let barrier = Barrier::new(alive.len());
        let results: Vec<(usize, Option<i64>)> = std::thread::scope(|s| {
            let hs: Vec<_> = alive
                .iter()
                .map(|&i| {
                    let (n, b) = (&nodes[i], &barrier);
                    s.spawn(move || {
                        b.wait();
                        (i, n.acquire("repo").unwrap())
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let winners: Vec<&(usize, Option<i64>)> = results.iter().filter(|(_, e)| e.is_some()).collect();
        assert_eq!(winners.len(), 1, "round {round}: {results:?}");
        let (w, epoch) = (winners[0].0, winners[0].1.unwrap());
        assert!(epoch > last && is_new(epoch), "round {round}: a new holder has a higher epoch: {last}, {epoch}");
        last = epoch;
        for &i in &alive {
            assert_eq!(nodes[i].owns("repo"), i == w, "round {round}: node n{i}");
        }
        assert_eq!(record(&nodes[w], "repo"), Some((format!("n{w}"), epoch)));
        assert_eq!(nodes[w].acquire("repo").unwrap(), Some(epoch), "taking it again keeps the epoch");
        let loser = *alive.iter().find(|&&i| i != w).unwrap();
        assert_eq!(nodes[loser].acquire("repo").unwrap(), None, "a held lease can't be taken");
        // The holder leaves, which releases the key for the next round.
        nodes[w].leave();
        alive.retain(|&i| i != w);
    }
}

/// A node that dies without cleaning up loses its keys to their preferred live nodes, with a
/// new epoch, and never while it could still have been acting on them. The nodes that take
/// them count takeovers; the frozen one counts what it fenced.
fn a_dead_nodes_keys_move_to_their_preferred_live_node(kind: Kind) {
    let Some(env) = Env::new(kind, "dead") else { return };
    let (a, b, c) = (env.join("a"), env.join("b"), env.join("c"));
    converge(&[a.clone(), b.clone(), c.clone()]);
    let keys = keys_for(&["a", "b", "c"], "a", "repo", 4);
    for k in &keys {
        assert!(matches!(a.route(k).unwrap(), Route::Local(_)));
    }
    let had: Vec<i64> = keys.iter().map(|k| a.epoch(k).unwrap()).collect();
    // Let a renewal go through, then freeze a (its threads stop; the watchdog fences it).
    std::thread::sleep(a.config().renew_every * 2);
    let spans = Spans::watch(&[a.clone(), b.clone(), c.clone()], &keys[0]);
    let frozen = Instant::now();
    a.fault_freeze(true);
    let validity = a.config().lease_validity();
    assert!(eventually(validity + Duration::from_secs(1), || !a.owns(&keys[0]) && a.stats().fenced >= 1), "a never fenced itself");
    a.fault_kill();
    assert!(eventually(Duration::from_secs(15), || keys.iter().all(|k| b.owns(k) || c.owns(k))), "keys never moved");
    let spans = spans.stop();
    let taken = spans.iter().filter(|s| s.0 != "a").map(|s| s.1).min().unwrap();
    assert!(taken >= frozen + a.config().lease_margin, "taken {:?} after the freeze", taken - frozen);
    eprintln!("{kind:?}: taken over {:?} after the freeze (lease {:?})", taken - frozen, a.config().lease_ttl);
    // Within a lease and one sweep (plus the heartbeat that first sees the silence, and a second
    // for slow calls), not at some later periodic scan.
    let cfg = a.config();
    let bound = cfg.lease_ttl + cfg.heartbeat + cfg.sweep_every + Duration::from_secs(1);
    assert!(taken - frozen <= bound, "taken {:?} after the freeze; a lease and a sweep is {bound:?}", taken - frozen);
    for (k, had) in keys.iter().zip(had) {
        let want = placement::rendezvous(k, ["b", "c"]).unwrap();
        let (holder, epoch) = record(&b, k).unwrap();
        assert!(holder == want && epoch > had, "{k} went to its preferred live node: {holder}, {had}, {epoch}");
        let new = if want == "b" { &b } else { &c };
        assert_eq!(new.unheld(k), Some(false), "a may still be finishing something for {k}");
    }
    assert_eq!(b.stats().takeovers + c.stats().takeovers, keys.len() as u64, "{:?} {:?}", b.stats(), c.stats());
}

/// A node that can't reach the backend stops acting as owner (Lost, unhealthy) before any other
/// node takes its key; when the backend is back, it gets the key back by rebalancing.
fn a_node_cut_off_from_the_backend_fences_itself_first_and_recovers(kind: Kind) {
    let Some(env) = Env::new(kind, "cutoff") else { return };
    let (a, b) = (env.join("a"), env.join("b"));
    converge(&[a.clone(), b.clone()]);
    let key = key_for(&["a", "b"], "a", "repo");
    let mut events = a.subscribe_ownership();
    assert!(matches!(a.route(&key).unwrap(), Route::Local(_)));
    assert!(a.is_healthy());
    let spans = Spans::watch(&[a.clone(), b.clone()], &key);

    a.fault_db(true);
    assert!(eventually(Duration::from_secs(10), || !a.owns(&key)), "a never fenced itself");
    // The lease can lapse at its local deadline a moment before the failing heartbeat marks the
    // node unhealthy (under load either comes first); fencing before b takes over is checked by
    // the spans below.
    assert!(eventually(Duration::from_secs(5), || !a.is_healthy()), "a never went unhealthy");
    match a.route(&key) {
        Ok(Route::Local(_)) => panic!("routed locally without a valid lease"),
        Ok(_) | Err(Error::Fault(_)) => {}
        Err(e) => panic!("{e}"),
    }
    let mut got = Vec::new();
    assert!(eventually(Duration::from_secs(2), || {
        got.extend(drain_events(&mut events));
        got.len() >= 2
    }));
    let [Ownership::Acquired { key: acquired, epoch: first }, Ownership::Lost { key: lost }] = &got[..] else { panic!("{got:?}") };
    assert!(*acquired == key && *lost == key, "{got:?}");
    assert!(eventually(Duration::from_secs(15), || b.owns(&key)), "b never took over");

    a.fault_db(false);
    assert!(eventually(Duration::from_secs(15), || a.owns(&key)), "a never got its key back");
    assert!(eventually(Duration::from_secs(2), || a.is_healthy()));
    assert!(!b.owns(&key));
    spans.stop();
    let back = drain_events(&mut events);
    assert!(matches!(&back[..], [Ownership::Acquired { key: k, epoch }] if *k == key && epoch > first), "{first}, {back:?}");
}

/// Draining hands every key to the remaining nodes, each taken by its new preferred node soon
/// after it was released (not after a lease's length), and the node then leaves. Handoffs count
/// as handoffs, never as takeovers or failures.
fn draining_hands_everything_over(kind: Kind) {
    let Some(env) = Env::new(kind, "drain") else { return };
    let nodes: HashMap<&str, Arc<Cluster>> = [("a", env.join("a")), ("b", env.join("b")), ("c", env.join("c"))].into_iter().collect();
    converge(&nodes.values().cloned().collect::<Vec<_>>());
    let keys: Vec<String> = (0..24).map(|i| format!("repo_{i:02}")).collect();
    for k in &keys {
        let owner = placement::rendezvous(k, ["a", "b", "c"]).unwrap();
        assert!(matches!(nodes[owner].route(k).unwrap(), Route::Local(_)), "{k}");
    }
    let numbers: HashMap<&String, i64> = keys.iter().map(|k| (k, record(&nodes["a"], k).unwrap().1)).collect();
    let a = nodes["a"].clone();
    let a_keys: Vec<String> = keys.iter().filter(|k| a.owns(k)).cloned().collect();
    assert!(a_keys.len() >= 4, "{}", a_keys.len());
    let started = Instant::now();
    rt().block_on(a.drain(Duration::from_secs(10)));
    assert!(a.owned().is_empty() && !a.is_healthy());
    let moved = eventually(Duration::from_secs(10), || a_keys.iter().all(|k| nodes["b"].owns(k) || nodes["c"].owns(k)));
    let took = started.elapsed();
    assert!(moved, "keys left unowned");
    eprintln!("{kind:?}: drained and taken over {} keys in {took:?}", a_keys.len());
    assert!(took < a.config().lease_ttl * 2, "released keys are taken at once, not after they'd have expired: {took:?}");
    for k in &a_keys {
        let want = placement::rendezvous(k, ["b", "c"]).unwrap();
        let (holder, epoch) = record(&nodes["b"], k).unwrap();
        assert!(holder == want && epoch > numbers[k], "{k}: {holder}, {}, {epoch}", numbers[k]);
        assert_eq!(nodes[want].unheld(k), Some(false), "{k}: handed over, which says nothing of what a still does");
    }
    for k in keys.iter().filter(|k| !a_keys.contains(k)) {
        assert_eq!(record(&nodes["b"], k).unwrap().1, numbers[k], "{k} didn't move");
        assert!(nodes.values().any(|n| n.unheld(k) == Some(true)), "{k}: nobody had it before");
    }
    let s = a.stats();
    assert_eq!((s.handoffs, s.handoff_failures), (a_keys.len() as u64, 0), "{s:?}");
    assert_eq!(nodes["b"].stats().takeovers + nodes["c"].stats().takeovers, 0);
    assert!(eventually(Duration::from_secs(5), || nodes["b"].nodes().iter().all(|n| n.id != "a")));
}

/// A node that joins held (a process started beside the one it takes over from, not answering
/// yet) is placed nothing and takes nothing, whichever node asks; once it serves, the keys it's
/// preferred for move to it.
fn a_held_node_takes_nothing_until_it_serves(kind: Kind) {
    let Some(env) = Env::new(kind, "held") else { return };
    let (a, b) = (env.join("a"), env.join("b"));
    converge(&[a.clone(), b.clone()]);
    let c = env.join_with(ClusterConfig { held: true, ..env.config("c") });
    let keys = keys_for(&["a", "b", "c"], "c", "held_", 6);
    // Once every node has heard of c, and past a few rebalancing rounds, nothing is c's.
    std::thread::sleep(a.config().node_ttl.max(a.config().rebalance_every * 3));
    for k in &keys {
        let want = placement::rendezvous(k, ["a", "b"]).unwrap();
        for n in [&a, &b, &c] {
            match n.route(k).unwrap() {
                Route::Local(_) => assert_eq!(n.node_id(), want, "{k}"),
                Route::Forward(o) => assert_eq!(o.id, want, "{k}"),
                r => panic!("{k}: {r:?}"),
            }
        }
        assert!(c.acquire(k).unwrap().is_none() && !c.owns(k), "{k}");
    }
    assert!(a.nodes().iter().chain(b.nodes().iter()).all(|n| n.id != "c"));
    assert!(c.is_held() && c.owned().is_empty());

    c.serve().unwrap();
    assert!(!c.is_held());
    assert!(eventually(Duration::from_secs(20), || keys.iter().all(|k| c.owns(k))), "c never took the keys it's preferred for");
    assert!(eventually(Duration::from_secs(5), || [&a, &b].iter().all(|n| n.nodes().iter().any(|n| n.id == "c"))));
}

/// A pinned node id can't run twice: a second process waits for the first to look dead (and
/// fails if it doesn't), takes over its keys as a new holder, and the first, waking up, owns
/// nothing and can't take leases.
fn a_pinned_node_id_waits_for_its_previous_incarnation(kind: Kind) {
    let Some(env) = Env::new(kind, "pinned") else { return };
    let a1 = env.join("a");
    let first = a1.acquire("k").unwrap().unwrap();
    let started = Instant::now();
    let err = Cluster::join(env.backend(), env.config("a")).unwrap_err();
    assert!(matches!(err, Error::NodeIdInUse(_)), "{err}");
    assert!(started.elapsed() >= a1.config().lease_ttl, "it waited for the other process first");

    a1.fault_freeze(true);
    let a2 = env.join("a");
    assert!(eventually(Duration::from_secs(15), || a2.owns("k")));
    let second = a2.epoch("k").unwrap();
    assert!(second > first && a2.unheld("k") == Some(false), "a new incarnation is a new holder: {first}, {second}");
    assert!(!a1.owns("k"));

    a1.fault_freeze(false);
    assert!(eventually(Duration::from_secs(5), || !a1.is_healthy()));
    assert_eq!(a1.acquire("other").unwrap(), None, "the replaced process can't take leases");
    std::thread::sleep(a2.config().lease_ttl);
    assert!(a2.owns("k") && a2.is_healthy());
    assert_eq!(record(&a2, "k").unwrap().1, second);
    drop(a1);
    // The old process leaving doesn't remove the new one.
    std::thread::sleep(a2.config().heartbeat * 3);
    assert!(a2.is_healthy() && a2.nodes().iter().any(|n| n.id == "a"));
}

/// Nodes that move a key only when they're told to.
fn quiet(env: &Env, id: &str) -> Arc<Cluster> {
    let mut c = env.config(id);
    c.sweep_every = Duration::from_secs(60);
    c.rebalance_every = Duration::from_secs(60);
    env.join_with(c)
}

/// Products store a lease's number and refuse a lower one. So with every new holder it's higher than all before: also if the key was
/// given up for good, if the record is of an older copy, or if somebody's clock was ahead.
fn a_number_is_higher_than_all_before_whatever_the_record_says(kind: Kind) {
    let Some(env) = Env::new(kind, "numbers") else { return };
    let a = quiet(&env, "a");
    let first = a.acquire("k").unwrap().unwrap();
    assert!(is_new(first), "{first}");
    assert!(a.retire("k"));
    assert!(eventually(Duration::from_secs(10), || record(&a, "k").is_none()), "it's given up");
    let again = a.acquire("k").unwrap().unwrap();
    assert!(again > first, "{first}, {again}");
    let ahead = now_ms() + 3_600_000;
    let (mut holder, mut last) = (a, again);
    // As versions before counted; as far ahead as an hour; and one that ends in zeros, which a store of decimals could shorten.
    for (i, (said, next)) in [(1, None), (40, None), (ahead, Some(ahead + 1)), (2_000_000_000_000, Some(2_000_000_000_001))].into_iter().enumerate() {
        holder.leave();
        env.set_epoch("k", Some(said));
        // Then only the time counts, and two nodes may see DynamoDB's up to a second apart: its answers name whole seconds.
        std::thread::sleep(Duration::from_millis(if kind == Kind::DynamoDb { 1_100 } else { 5 }));
        // (It may take the lease by itself as soon as it's there.)
        let b = quiet(&env, &format!("b{i}"));
        let mut got = None;
        assert!(eventually(Duration::from_secs(10), || {
            got = b.acquire("k").unwrap();
            got.is_some()
        }));
        let got = got.unwrap();
        match next {
            Some(next) => assert_eq!(got, next, "one more than {said}"),
            None => assert!(got > last && is_new(got), "after {said}: {last}, {got}"),
        }
        assert_eq!(record(&b, "k").unwrap(), (format!("b{i}"), got));
        (holder, last) = (b, got);
    }
}

/// A record whose number can't be read: nobody takes that lease, and whoever comes across it keeps the others.
fn a_lease_without_a_number_costs_no_other(kind: Kind) {
    // (The others' columns take nothing else.)
    if kind != Kind::DynamoDb {
        return;
    }
    let Some(env) = Env::new(kind, "nonumber") else { return };
    let a = quiet(&env, "a");
    assert!(a.acquire("bad").unwrap().is_some() && a.acquire("good").unwrap().is_some());
    a.leave();
    env.set_epoch("bad", None);
    let b = quiet(&env, "b");
    assert!(eventually(Duration::from_secs(10), || b.acquire("good").unwrap().is_some()));
    assert_eq!(b.acquire("bad").unwrap(), None);
    std::thread::sleep(b.config().lease_ttl * 2);
    assert!(b.owns("good") && b.is_healthy() && !b.owns("bad"));
    assert!(b.acquire("other").unwrap().is_some());
}

/// Who remembers a lease's state can tell that it changed hands, was let go, or that its holder died.
fn a_leases_state_says_whether_it_holds(kind: Kind) {
    let Some(env) = Env::new(kind, "state") else { return };
    let a = quiet(&env, "a");
    let b = env.join_with(ClusterConfig { held: true, ..env.config("b") });
    assert_eq!(b.lease_state("k").unwrap(), None);
    let first = a.acquire("k").unwrap().unwrap();
    let held = |epoch| Some(LeaseState { node: "a".into(), epoch, runs: true });
    assert_eq!((a.lease_state("k").unwrap(), b.lease_state("k").unwrap()), (held(first), held(first)));
    assert!(a.retire("k"));
    assert!(eventually(Duration::from_secs(10), || b.lease_state("k").unwrap().is_none()), "given up for good");
    let second = a.acquire("k").unwrap().unwrap();
    assert!(second > first);
    assert_eq!(b.lease_state("k").unwrap(), held(second));
    a.fault_kill();
    assert!(eventually(Duration::from_secs(15), || b.lease_state("k").unwrap().is_some_and(|s| !s.runs && s.epoch == second)), "it ran out");
}
