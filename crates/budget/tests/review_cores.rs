//! rv-wire: a node's cores: every place comes back, nobody waits for good, nothing is kept, and what a small question costs
//! beside an owner who was alone.

use budget::Who;
use budget::cores::{Cores, Gate, Runs, Timed};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn compute(d: Duration) {
    let began = Instant::now();
    while began.elapsed() < d {
        std::hint::spin_loop();
    }
}

const MS: Duration = Duration::from_millis(1);

/// A command that computes so many milliseconds, a pause after each.
async fn command(runs: &Arc<Runs>, ms: usize) {
    let work = std::pin::pin!(async {
        for _ in 0..ms {
            compute(MS);
            tokio::task::yield_now().await;
        }
    });
    Timed::new(runs, None, Gate::new(runs, work)).await;
}

/// Each place can be had, all at once.
async fn all_places(cores: &Arc<Cores>, places: usize) -> usize {
    let runs = cores.runs(&Who::new("counts", "counts"));
    let mut had = vec![];
    for _ in 0..places {
        match tokio::time::timeout(Duration::from_secs(3), runs.beside()).await {
            Ok(b) => had.push(b),
            Err(_) => break,
        }
    }
    had.len()
}

/// Statements that are killed, dropped in every state, sorts beside them, long calls that end in the middle or panic:
/// afterwards each place is there, nobody waits, and in a few seconds nothing is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_place_comes_back_whatever_becomes_of_its_statement() {
    const PLACES: usize = 3;
    let cores = Cores::new(PLACES);
    let (began, over) = (Instant::now(), Arc::new(AtomicUsize::new(0)));
    let mut all = vec![];
    for n in 0..60u64 {
        let (cores, over) = (cores.clone(), over.clone());
        all.push(tokio::spawn(async move {
            let mut seed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut dice = |of: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % of
            };
            while began.elapsed() < Duration::from_secs(12) {
                let runs = cores.runs(&Who::new(&format!("o{}", dice(7)), &format!("d{}", dice(20))));
                runs.had(Duration::from_millis(dice(300)));
                let (how, wait) = (dice(7), Duration::from_micros(dice(25_000)));
                let its = runs.clone();
                match how {
                    // It is dropped, wherever it is just then.
                    0 | 1 => _ = tokio::time::timeout(wait, command(&its, 20)).await,
                    2 => {
                        let task = tokio::spawn(async move { command(&its, 20).await });
                        tokio::time::sleep(wait).await;
                        task.abort();
                    }
                    // Killed, wherever it is.
                    3 => {
                        let task = tokio::spawn(async move { command(&its, 10).await });
                        tokio::time::sleep(wait).await;
                        runs.end();
                        tokio::time::timeout(Duration::from_secs(10), task).await.expect("who is killed isn't left waiting").unwrap();
                    }
                    4 => {
                        if let Ok(b) = tokio::time::timeout(wait, its.beside()).await {
                            let sorts = tokio::task::spawn_blocking(move || {
                                let _b = b;
                                compute(3 * MS);
                            });
                            drop(sorts);
                        }
                    }
                    5 => {
                        let work = std::pin::pin!(async {
                            for _ in 0..3 {
                                let r = tokio::task::block_in_place(|| {
                                    compute(6 * MS);
                                    its.go_on(|| if wait > 12 * MS { Err(()) } else { Ok(()) })
                                });
                                if r.is_err() {
                                    return;
                                }
                            }
                        });
                        Timed::new(&runs, None, Gate::new(&runs, work)).await;
                    }
                    _ => {
                        let task = tokio::spawn(async move {
                            let work = std::pin::pin!(async { compute(MS); if wait > MS { panic!("on purpose") } });
                            Timed::new(&its, None, Gate::new(&its, work)).await
                        });
                        let _ = task.await;
                    }
                }
                over.fetch_add(1, SeqCst);
            }
        }));
    }
    for t in all {
        tokio::time::timeout(Duration::from_secs(30), t).await.expect("somebody waits for good").unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let there = all_places(&cores, PLACES).await;
    println!("after {} commands {there} of {PLACES} places are there, and somebody waits: {}", over.load(SeqCst), cores.wanted());
    assert!(there == PLACES && !cores.wanted());
    let began = Instant::now();
    while !cores.is_empty() && began.elapsed() < Duration::from_secs(15) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(cores.is_empty());
}

/// One connection of an owner stays, and their other databases are used once: those are forgotten all the same.
#[tokio::test]
async fn databases_nobody_uses_are_forgotten_beside_one_that_is_used() {
    let cores = Cores::new(1);
    let stays = cores.runs(&Who::new("owner", "stays"));
    let before = LIVE.load(SeqCst);
    for n in 0..20_000 {
        let runs = cores.runs(&Who::new("owner", &format!("my-{n}")));
        runs.had(5 * MS);
    }
    tokio::time::sleep(Duration::from_secs(8)).await;
    let kept = LIVE.load(SeqCst) - before;
    println!("8 s after 20,000 databases were used for 5 ms each: {} KB are kept", kept >> 10);
    drop(stays);
    assert!(kept < 64 << 10, "{kept}");
}

/// An owner has had the node for themselves for more than ten seconds, with many short commands; then somebody else asks one
/// small question, as whoever comes now and then does.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_small_question_beside_an_owner_who_was_alone() {
    for connections in [1, 50, 500] {
        let (cores, over) = (Cores::new(1), Arc::new(AtomicBool::new(false)));
        let mut busy = vec![];
        for _ in 0..connections {
            let (runs, over) = (cores.runs(&Who::new("busy", "d")), over.clone());
            busy.push(tokio::spawn(async move {
                while !over.load(SeqCst) {
                    command(&runs, 4).await;
                }
            }));
        }
        let asks = cores.runs(&Who::new("small", "d"));
        command(&asks, 1).await;
        let mut took = vec![];
        for silent in [10_500, 100, 100, 100] {
            tokio::time::sleep(Duration::from_millis(silent)).await;
            let asked = Instant::now();
            let its = asks.clone();
            tokio::spawn(async move { command(&its, 1).await }).await.unwrap();
            took.push((silent, asked.elapsed()));
        }
        over.store(true, SeqCst);
        for t in busy {
            t.await.unwrap();
        }
        println!("beside {connections} connections with commands of 4 ms: (ms silent before, a question of 1 ms) {took:?}");
    }
}

/// One owner's work is one long call that asks every 20 ms, another's gives its thread back every 5 ms: either has half, on one
/// place and on two (where each has two such).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_calls_and_short_slices_have_the_same() {
    let mut all = vec![];
    for places in [1, 2] {
        let cores = Cores::new(places);
        let done: Vec<_> = (0..2).map(|_| Arc::new(AtomicUsize::new(0))).collect();
        let (began, lasts) = (Instant::now(), Duration::from_secs(4));
        let mut tasks = vec![];
        for _ in 0..places {
            let (runs, sum) = (cores.runs(&Who::new("calls", "d")), done[0].clone());
            tasks.push(tokio::spawn(async move {
                let work = std::pin::pin!(async {
                    tokio::task::block_in_place(|| {
                        while began.elapsed() < lasts {
                            compute(20 * MS);
                            sum.fetch_add(20, SeqCst);
                            runs.go_on(|| Ok::<_, ()>(())).unwrap();
                        }
                    });
                });
                Timed::new(&runs, None, Gate::new(&runs, work)).await;
            }));
            let (runs, sum) = (cores.runs(&Who::new("slices", "d")), done[1].clone());
            tasks.push(tokio::spawn(async move {
                let work = std::pin::pin!(async {
                    while began.elapsed() < lasts {
                        compute(5 * MS);
                        sum.fetch_add(5, SeqCst);
                        tokio::task::yield_now().await;
                    }
                });
                Timed::new(&runs, None, Gate::new(&runs, work)).await;
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        let had: Vec<_> = done.iter().map(|d| d.load(SeqCst)).collect();
        println!("{places} places for 4 s: long calls had {} ms, short slices {} ms", had[0], had[1]);
        all.push(had);
    }
    assert!(all.iter().all(|h| h[0].min(h[1]) * 3 > h[0].max(h[1]) * 2), "{all:?}");
}
