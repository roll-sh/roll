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
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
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
    ask("mysql_asks_going", false).await;
}

/// The same for clients that came by the node that stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_asks_on_another_node_than_the_one_that_goes_is_answered() {
    ask("mysql_asks_there", true).await;
}

async fn ask(world: &'static str, by_the_other: bool) {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    // As long as a real node's. On a busy machine the database's move alone takes more than half of [`GRACE`].
    let grace = MS * 10_000;
    let patient = World::patient(world, 1, Faults { latency: MS * 5, ..Default::default() });
    let (_w, mut all, id, url) = pair_in(Arc::new(World { grace, ..Arc::into_inner(patient).unwrap() })).await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..40 {
        clients.push((n, all[if by_the_other { 1 - at } else { at }].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    // What each was told is stored, and when; and the command that had no good answer: how long it had waited, and what it heard.
    let gone = AtomicBool::new(false);
    let gone = &gone;
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        let (mut rng, mut stored) = (StdRng::seed_from_u64(n as u64), Vec::new());
        for row in n * 10_000.. {
            let asked = Instant::now();
            if let Err(e) = c.query_drop(format!("INSERT INTO t VALUES ({row})")).await {
                return (stored, Some((row, asked.elapsed(), e.to_string())));
            }
            stored.push((row, Instant::now()));
            if gone.load(SeqCst) {
                break;
            }
            sleep(MS * rng.gen_range(50..150)).await;
        }
        (stored, None)
    });
    let began = Instant::now();
    let (of, stops) = tokio::join!(futures::future::join_all(asks), async {
        sleep(MS * 1000).await;
        let stops = Instant::now();
        tracing::info!("the node stops");
        leaves.leave().await;
        gone.store(true, SeqCst);
        stops
    });
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    assert!(of.iter().flat_map(|o| &o.0).all(|(row, _)| there.contains(row)), "an acknowledged row is lost");
    let mut seconds = [0; 20];
    of.iter().flat_map(|o| &o.0).for_each(|(_, at)| seconds[at.duration_since(began).as_secs().min(19) as usize] += 1);
    println!("ANSWERED in each second, the node stops after {:.1?}: {seconds:?}", stops - began);
    // (1053 with a row that is stored says that it may be: the database's move ended a statement that took longer than that has.)
    let (told, lost): (Vec<_>, Vec<_>) = of.into_iter().filter_map(|o| o.1).filter(|(row, ..)| there.contains(row)).partition(|(.., e)| e.contains("may be stored or not"));
    println!("ASKS {} of 40 were stored, and their clients don't know: {lost:?}; {} were told that they may be: {told:?}", lost.len(), told.len());
    assert!(lost.iter().all(|(_, waited, _)| *waited >= grace / 2), "{lost:#?}");
}

/// Clients that never pause: each asks again as soon as it has an answer. Their connections end with a command that surely wasn't run,
/// whatever moment that is: what is stored was answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_pauses_while_a_node_goes_loses_no_answer() {
    never_pause("mysql_never_pauses", false).await;
}

/// The same for clients that came by a node that stays, while the one that has their database goes: once that has moved, their way is
/// through the old node, and back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_never_pauses_on_another_node_than_the_one_that_goes_loses_no_answer() {
    never_pause("mysql_never_pauses_there", true).await;
}

async fn never_pause(world: &'static str, by_the_other: bool) {
    let (_w, mut all, id, url) = patient_pair(world).await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..20 {
        clients.push((n, all[if by_the_other { 1 - at } else { at }].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    let gone = Arc::new(AtomicBool::new(false));
    let asks = clients.into_iter().map(|(n, mut c)| {
        let gone = gone.clone();
        async move {
            for row in n * 100_000.. {
                let asked = Instant::now();
                if c.query_drop(format!("INSERT INTO t VALUES ({row})")).await.is_err() {
                    return Some((row, asked.elapsed()));
                }
                if gone.load(SeqCst) {
                    break;
                }
            }
            None
        }
    });
    let left = async {
        leaves.leave().await;
        // (Whose connection is still there then keeps it.)
        sleep(MS * 500).await;
        gone.store(true, SeqCst);
    };
    let (of, ()) = tokio::join!(futures::future::join_all(asks), left);
    let kept = of.iter().filter(|o| o.is_none()).count();
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    let lost: Vec<_> = of.into_iter().flatten().filter(|(row, _)| there.contains(row)).collect();
    println!("NEVER PAUSE: {} of 20 were stored, and their clients don't know: {lost:?}; {kept} kept their connection", lost.len());
    // (One that takes longer than half of the node's time may be.)
    assert!(lost.iter().all(|(_, waited)| *waited >= GRACE / 2), "{lost:?}");
}

/// Idle clients by the node that stays, whose sessions sleep on the one that goes. It ends them, each at a moment of its own, and
/// each asks something at about that time. An error is fine: a row that is stored without an answer isn't, unless its client had
/// waited for as long as half of the node's time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_asks_as_its_idle_connection_ends_isnt_left_in_doubt() {
    // As long as a real node's.
    let grace = MS * 10_000;
    let patient = World::patient("mysql_idle_there", 1, Faults { latency: MS * 5, ..Default::default() });
    let (_w, mut all, id, url) = pair_in(Arc::new(World { grace, ..Arc::into_inner(patient).unwrap() })).await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..200u32 {
        let mut c = all[1 - at].node.connect(&url).await.unwrap();
        c.query_drop("DO 1").await.unwrap();
        clients.push((n, c));
    }
    let leaves = all.remove(at);
    let cluster = leaves.cluster.clone();
    let asks = clients.into_iter().map(|(n, mut c)| {
        let cluster = cluster.clone();
        async move {
            // From here on its connections end.
            cluster.handed_over().await;
            let over = Instant::now();
            sleep(MS * 5 * n).await;
            let asked = Instant::now();
            c.query_drop(format!("INSERT INTO t VALUES ({n})")).await.map_err(|e| (n, asked - over, asked.elapsed(), e.to_string()))
        }
    });
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    let ended: Vec<_> = of.into_iter().filter_map(Result::err).collect();
    let mut lost: Vec<_> = ended.iter().filter(|e| there.contains(&i64::from(e.0))).collect();
    lost.sort_by_key(|e| e.2);
    println!("IDLE: {} of 200 had ended, stored without an answer: {}, having waited {:?} to {:?}: {:?}", ended.len(), lost.len(), lost.first().map(|e| e.2), lost.last().map(|e| e.2), lost.iter().take(4).collect::<Vec<_>>());
    assert!(lost.iter().all(|e| e.2 >= grace / 2), "{lost:?}");
}

/// Idle clients whose sessions sleep on the node that goes, and whose connections it hasn't ended yet when half of its time is over:
/// what they ask then isn't passed on to the database's next owner, as its answer may have no time left. (An idle connection ends
/// within 2 seconds, and half of this node's time is 1.5.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_asked_in_the_last_half_of_a_nodes_time_isnt_run() {
    let (_w, mut all, id, url) = patient_pair("mysql_last_half").await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..200 {
        let mut c = all[1 - at].node.connect(&url).await.unwrap();
        c.query_drop("DO 1").await.unwrap();
        clients.push((n, c));
    }
    let leaves = all.remove(at);
    let cluster = leaves.cluster.clone();
    let asks = clients.into_iter().map(|(n, mut c)| {
        let cluster = cluster.clone();
        async move {
            cluster.handed_over().await;
            sleep(GRACE * 3 / 5).await;
            c.query_drop(format!("INSERT INTO t VALUES ({n})")).await.is_ok()
        }
    });
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let there = rows(&mut all[0].node.connect(&url).await.unwrap()).await;
    println!("LAST HALF: {} of 200 were answered, {} rows are stored", of.iter().filter(|ok| **ok).count(), there.len());
    assert!(there.is_empty(), "{there:?}");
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
