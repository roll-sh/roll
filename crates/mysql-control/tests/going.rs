//! What clients hear of a node that stops. In a program of its own: it's a matter of time, and beside other tests of nodes even the
//! database's move takes most of it.

#[path = "../../tenant-log/tests/common/mod.rs"]
mod bucket;
mod common;
mod world;

use bucket::Faults;
use mysql_async::prelude::Queryable;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::sleep;
use world::*;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// Clients ask something ten times a second, directly at a node that goes. Each of its connections ends, but at a moment when nobody
/// waits for anything on it: whoever's command was stored hears so. That holds for commands that take less than the last step of the
/// node, half of its time (docs/mysql/README.md, "Who waits for a database of a node that stops"). One that wasn't stored says
/// nothing here: a client can't tell whether it was sent before its connection ended. (`who_has_just_asked_doesnt_rest` holds that
/// one that had arrived is waited for.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_asks_while_a_node_goes_is_answered() {
    // As long as a real node's. On a busy machine the database's move alone takes more than half of [`GRACE`].
    let grace = MS * 10_000;
    let patient = World::patient("mysql_asks_going", 1, Faults { latency: MS * 5, ..Default::default() });
    let (_w, mut all, id, url) = pair_in(Arc::new(World { grace, ..Arc::into_inner(patient).unwrap() })).await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..40 {
        clients.push((n, all[at].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    // What each was told is stored, and the command that had no answer: when it ended, how long it had waited.
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        let (mut rng, mut stored) = (StdRng::seed_from_u64(n as u64), Vec::new());
        for row in n * 10_000.. {
            let asked = Instant::now();
            if let Err(e) = c.query_drop(format!("INSERT INTO t VALUES ({row})")).await {
                return (stored, Some((row, Instant::now(), asked.elapsed(), e.to_string())));
            }
            stored.push(row);
            sleep(MS * rng.gen_range(50..150)).await;
        }
        (stored, None)
    });
    let began = Instant::now();
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    assert!(of.iter().flat_map(|o| &o.0).all(|row| there.contains(row)), "an acknowledged row is lost");
    let lost: Vec<(Duration, String)> = of
        .iter()
        .filter_map(|o| o.1.as_ref())
        .filter(|(row, ..)| there.contains(row))
        .map(|(row, at, waited, e)| (*waited, format!("row {row}, after {:.1?}, having waited {waited:.1?}: {e}", at.duration_since(began))))
        .collect();
    println!("ASKS {} of 40 were stored, and their clients don't know: {lost:#?}", lost.len());
    assert!(lost.iter().all(|(waited, _)| *waited >= grace / 2), "{lost:#?}");
}

/// Clients that never pause: each asks again as soon as it has an answer. Their connections end with a command that surely wasn't run,
/// whatever moment that is: what is stored was answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_pauses_while_a_node_goes_loses_no_answer() {
    let (_w, mut all, id, url) = patient_pair("mysql_never_pauses").await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..20 {
        clients.push((n, all[at].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        for row in n * 100_000.. {
            let asked = Instant::now();
            if c.query_drop(format!("INSERT INTO t VALUES ({row})")).await.is_err() {
                return Some((row, asked.elapsed()));
            }
        }
        None
    });
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    let lost: Vec<_> = of.into_iter().flatten().filter(|(row, _)| there.contains(row)).collect();
    println!("NEVER PAUSE: {} of 20 were stored, and their clients don't know: {lost:?}", lost.len());
    // (One that takes longer than half of the node's time may be.)
    assert!(lost.iter().all(|(_, waited)| *waited >= GRACE / 2), "{lost:?}");
}

/// Commands that take a second, one after the other: whoever's is running when the last step of a node that goes begins has the rest
/// of it, half of the node's time, for the answer. (rv-wire's. Stored or not: it was surely running, and the database's node may end
/// it when its client goes. Nothing begins after that; one that is asked later isn't run.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_that_runs_when_a_nodes_last_step_begins_is_answered() {
    let (_w, mut all, id, url) = patient_pair("mysql_runs_going").await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..10 {
        clients.push((n, all[at].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    let began = Instant::now();
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        // At any moment some begin, and some end.
        sleep(MS * 100 * n as u32).await;
        for row in n * 1000.. {
            let asked = Instant::now();
            if let Err(e) = c.query_drop(format!("INSERT INTO t SELECT {row} + SLEEP(1)")).await {
                let waited = asked.elapsed();
                println!("ENDED {n}: asked at {:?}, waited {waited:?}: {e}", asked - began);
                return Some((asked - began, waited, e.to_string()));
            }
            sleep(MS * 100).await;
        }
        None
    });
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    // (One that asks on a connection that had ended hears so at once. And 1053 is an answer: the command failed.)
    let ran = |asked: &Duration, waited: &Duration, e: &str| *asked < GRACE / 2 && *waited > MS * 300 && *waited < GRACE / 2 && !e.contains("1053");
    let cut: Vec<_> = of.into_iter().flatten().filter(|(asked, waited, e)| ran(asked, waited, e)).collect();
    println!("CUT {} of 10 while their command ran: {cut:#?}", cut.len());
    assert!(cut.is_empty(), "{cut:#?}");
}
