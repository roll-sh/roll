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

/// One connection of an owner stays, and their other databases are used once: those are forgotten all the same. (It counts the memory of
/// all that runs: `--test-threads=1`.)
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

/// Commands of one connection after the other: each is given up in the middle of a sort, which goes on for long on its own thread.
/// The next command has no more than its turn for that, and waits as others do.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_sort_that_outlives_its_command_is_no_pass_for_the_next() {
    let cores = Cores::new(2);
    let (left, other) = (cores.runs(&Who::new("a", "d")), cores.runs(&Who::new("b", "d")));
    // (Neither is alone, and the first had much.)
    command(&other, 1).await;
    left.had(Duration::from_millis(900));
    for round in 0..5 {
        let its = left.clone();
        let over = Arc::new(AtomicBool::new(false));
        let ends = over.clone();
        let sorts = async move {
            let work = std::pin::pin!(async {
                let place = its.beside().await;
                tokio::task::spawn_blocking(move || {
                    let _place = place;
                    while !ends.load(SeqCst) {
                        std::thread::sleep(MS);
                    }
                }).await.unwrap();
            });
            Timed::new(&its, None, Gate::new(&its, work)).await;
        };
        assert!(tokio::time::timeout(Duration::from_millis(150), sorts).await.is_err());
        // The sort has one place, and this the other.
        let second = tokio::time::timeout(Duration::from_secs(5), other.beside()).await.expect("there are two places");
        left.had(Duration::from_millis(900));
        let went = tokio::time::timeout(Duration::from_millis(150), command(&left, 1)).await.is_ok();
        assert!(!went, "round {round}: it computed without a place beside a sort that nobody waits for");
        drop(second);
        tokio::time::timeout(Duration::from_secs(5), command(&left, 1)).await.expect("its turn comes");
        over.store(true, SeqCst);
        let both = async { (left.beside().await, other.beside().await) };
        drop(tokio::time::timeout(Duration::from_secs(5), both).await.expect("both places come back"));
    }
}

/// Commands that sort in their gates, of three owners on as many connections as fit: killed, given up, and the connection goes on with
/// the next. Nobody stands still, and nothing is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sorts_in_their_gates_on_connections_that_go_on() {
    for places in [1usize, 2, 4] {
        let cores = Cores::new(places);
        let (began, done) = (Instant::now(), Arc::new(AtomicUsize::new(0)));
        let mut all = vec![];
        for n in 0..24u64 {
            let (runs, done) = (cores.runs(&Who::new(&format!("o{}", n % 3), &format!("d{}", n % 5))), done.clone());
            all.push(tokio::spawn(async move {
                let mut seed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let mut dice = |of: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % of };
                while began.elapsed() < Duration::from_secs(8) {
                    let (its, how, wait) = (runs.clone(), dice(4), Duration::from_micros(dice(40_000)));
                    let task = tokio::spawn(async move {
                        let inner = its.clone();
                        let work = std::pin::pin!(async {
                            for _ in 0..3 {
                                compute(3 * MS);
                                tokio::task::yield_now().await;
                                compute(3 * MS);
                                let place = inner.beside().await;
                                tokio::task::spawn_blocking(move || { let _place = place; compute(4 * MS) }).await.unwrap();
                                tokio::task::block_in_place(|| { compute(2 * MS); inner.go_on(|| Ok::<_, ()>(())).unwrap() });
                            }
                        });
                        Timed::new(&its, None, Gate::new(&its, work)).await;
                    });
                    tokio::time::sleep(wait).await;
                    match how {
                        0 => task.abort(),
                        1 => runs.end(),
                        _ => {}
                    }
                    match tokio::time::timeout(Duration::from_secs(20), task).await.expect("nobody goes on") {
                        Err(e) if e.is_panic() => panic!("{e}"),
                        _ => _ = done.fetch_add(1, SeqCst),
                    }
                }
            }));
        }
        for t in all {
            tokio::time::timeout(Duration::from_secs(40), t).await.expect("nobody goes on").unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let there = all_places(&cores, places).await;
        println!("{places} places: {} commands with sorts, {there} places are there, and somebody waits: {}", done.load(SeqCst), cores.wanted());
        assert!(there == places && !cores.wanted());
    }
}

/// Sixteen places, thirty owners who never pause, and one with eight connections in longer pieces, who pauses a moment after each round.
/// A piece counts when it is over: until then its owner is still the one who had the least, and has the next place too. (Who has a place
/// here sleeps, so the machine needn't have as many processors.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_pauses_after_each_round_has_no_more_than_their_share() {
    let mut all = vec![];
    for pause in [0, 60] {
        let cores = Cores::new(16);
        let (began, lasts) = (Instant::now(), Duration::from_secs(8));
        let sums: Vec<_> = (0..2).map(|_| Arc::new(AtomicUsize::new(0))).collect();
        let mut tasks = vec![];
        for n in 0..60 {
            let (runs, sum) = (cores.runs(&Who::new(&format!("o{}", n % 30), "d")), sums[0].clone());
            tasks.push(tokio::spawn(async move {
                while began.elapsed() < lasts {
                    let (_place, one) = (runs.beside().await, Instant::now());
                    tokio::time::sleep(20 * MS).await;
                    sum.fetch_add(one.elapsed().as_millis() as usize, SeqCst);
                }
            }));
        }
        let (runs, sum) = ((0..8).map(|_| cores.runs(&Who::new("one", "d"))).collect::<Vec<_>>(), sums[1].clone());
        tasks.push(tokio::spawn(async move {
            while began.elapsed() < lasts {
                let round: Vec<_> = runs.iter().map(|r| {
                    let (r, sum) = (r.clone(), sum.clone());
                    tokio::spawn(async move {
                        let (_place, one) = (r.beside().await, Instant::now());
                        tokio::time::sleep(100 * MS).await;
                        sum.fetch_add(one.elapsed().as_millis() as usize, SeqCst);
                    })
                }).collect();
                for r in round {
                    r.await.unwrap();
                }
                tokio::time::sleep(pause * MS).await;
            }
        }));
        for t in tasks {
            t.await.unwrap();
        }
        let of = |n: usize| sums[n].load(SeqCst) as f64 / began.elapsed().as_millis() as f64;
        println!("a pause of {pause} ms after each round: the one has {:.2} places, each of the others {:.2}; fair is {:.2}", of(1), of(0) / 30.0, 16.0 / 31.0);
        all.push(of(1));
    }
    assert!(all.iter().all(|had| *had < 2.0 * 16.0 / 31.0), "{all:?}");
}

/// Commands of `piece` one after the other, each found on a socket, until `over`. What was computed, and the longest that one took. (They
/// sleep on their thread, so the machine needn't have as many processors.)
fn commands(cores: &Arc<Cores>, owner: &str, piece: Duration, over: &Arc<AtomicBool>) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (runs, over, sum, longest) = (cores.runs(&Who::new(owner, "d")), over.clone(), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let told = (sum.clone(), longest.clone());
    tokio::spawn(async move {
        while !over.load(SeqCst) {
            let asked = Instant::now();
            Timed::new(&runs, Some(asked), Gate::new(&runs, std::pin::pin!(async { std::thread::sleep(piece) }))).await;
            sum.fetch_add(piece.as_millis() as usize, SeqCst);
            longest.fetch_max(asked.elapsed().as_millis() as usize, SeqCst);
            tokio::time::sleep(MS).await;
        }
    });
    told
}

/// One statement in slices of 5 ms until `over`.
fn statement(cores: &Arc<Cores>, owner: &str, over: &Arc<AtomicBool>) -> Arc<AtomicUsize> {
    let (runs, over, sum) = (cores.runs(&Who::new(owner, "d")), over.clone(), Arc::new(AtomicUsize::new(0)));
    let told = sum.clone();
    tokio::spawn(async move {
        let work = std::pin::pin!(async {
            while !over.load(SeqCst) {
                std::thread::sleep(5 * MS);
                sum.fetch_add(5, SeqCst);
                tokio::task::yield_now().await;
            }
        });
        Timed::new(&runs, Some(Instant::now()), Gate::new(&runs, work)).await;
    });
    told
}

/// Six places. One customer has four connections with commands of 4 ms, another one long statement: nobody ever lacks a place. Then the
/// other has forty statements. Whoever took what nobody wanted owes nothing for it: they go on with their half.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn who_took_only_what_was_free_owes_nothing() {
    let mut all = vec![];
    for before in [1, 2, 3, 4, 5, 6] {
        let (cores, over) = (Cores::new(6), Arc::new(AtomicBool::new(false)));
        let short: Vec<_> = (0..4).map(|_| commands(&cores, "short", 4 * MS, &over)).collect();
        let long = statement(&cores, "long", &over);
        let sum = || short.iter().map(|(s, _)| s.load(SeqCst)).sum::<usize>();
        tokio::time::sleep(Duration::from_secs(before)).await;
        let (had, others) = (sum(), long.load(SeqCst));
        let waited = short.iter().map(|(_, l)| l.swap(0, SeqCst)).max().unwrap();
        let more: Vec<_> = (0..40).map(|_| statement(&cores, "long", &over)).collect();
        let (began, mut each) = (Instant::now(), vec![]);
        for _ in 0..12 {
            let was = sum();
            tokio::time::sleep(100 * MS).await;
            each.push(sum() - was);
        }
        let took = began.elapsed();
        over.store(true, SeqCst);
        tokio::time::sleep(300 * MS).await;
        let longest = short.iter().map(|(_, l)| l.load(SeqCst)).max().unwrap();
        println!("{before} s beside one statement: the short commands had {had} ms, it {others} ms, the longest took {waited} ms. Then beside forty for {took:?}: in each tenth of a second they had {each:?} ms, the longest took {longest} ms; the forty had {} ms", more.iter().map(|m| m.load(SeqCst)).sum::<usize>());
        all.push(longest);
    }
    assert!(all.iter().all(|longest| *longest < 200), "the longest command of 4 ms, in ms: {all:?}");
}

/// Two places, and one customer with commands of 4 ms on two connections. Another has two pieces at once and then pauses: 60 ms are enough
/// for nobody to wait, and for all to begin anew. The small ones have no less for that. (They have little either way: a place that they
/// leave for a moment is taken for a whole piece.)
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_beginning_cant_be_brought_about() {
    let mut all = vec![];
    for (piece, pause) in [(100, 0), (100, 60), (300, 0), (300, 60)] {
        let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
        let small: Vec<_> = (0..2).map(|_| commands(&cores, "small", 4 * MS, &over)).collect();
        let runs: Vec<_> = (0..2).map(|_| cores.runs(&Who::new("pauses", "d"))).collect();
        let (began, had) = (Instant::now(), Arc::new(AtomicUsize::new(0)));
        while began.elapsed() < Duration::from_secs(5) {
            let round: Vec<_> = runs.iter().map(|r| {
                let (r, had) = (r.clone(), had.clone());
                tokio::spawn(async move {
                    let _place = r.beside().await;
                    tokio::time::sleep(piece * MS).await;
                    had.fetch_add(piece as usize, SeqCst);
                })
            }).collect();
            for r in round {
                r.await.unwrap();
            }
            tokio::time::sleep(pause * MS).await;
        }
        let of = |ms: usize| ms as f64 / began.elapsed().as_millis() as f64;
        let small = of(small.iter().map(|(s, _)| s.load(SeqCst)).sum());
        over.store(true, SeqCst);
        println!("pieces of {piece} ms, a pause of {pause} ms: who pauses has {:.2} places, the small commands {small:.2}", of(had.load(SeqCst)));
        all.push(small);
    }
    // (While the other pauses they alone have the places. Beside pieces of 300 ms they had 0.12 to 0.18 when a new beginning could be
    // brought about, and 0.24 to 0.96 since, on several machines.)
    assert!(all[1] > 0.2 && all[3] > 0.2, "{all:?}");
}

/// Two places, six customers who always wait with pieces of 20 ms, and one with pieces of 100 ms on so many connections. One that asks
/// while another of its pieces runs hasn't rested.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_pieces_on_several_connections_have_their_share() {
    let mut all = vec![];
    for connections in [1, 2, 3, 6] {
        let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
        let hold = |owner: String, piece: u64| {
            let (runs, over, had) = (cores.runs(&Who::new(&owner, "d")), over.clone(), Arc::new(AtomicUsize::new(0)));
            let told = had.clone();
            tokio::spawn(async move {
                while !over.load(SeqCst) {
                    let (_place, since) = (runs.beside().await, Instant::now());
                    tokio::time::sleep(Duration::from_millis(piece)).await;
                    had.fetch_add(since.elapsed().as_millis() as usize, SeqCst);
                }
            });
            told
        };
        let others: Vec<_> = (0..18).map(|n| hold(format!("o{}", n % 6), 20)).collect();
        let one: Vec<_> = (0..connections).map(|_| hold("one".into(), 100)).collect();
        let began = Instant::now();
        tokio::time::sleep(Duration::from_secs(8)).await;
        over.store(true, SeqCst);
        let of = |all: &[Arc<AtomicUsize>]| all.iter().map(|h| h.load(SeqCst)).sum::<usize>() as f64 / began.elapsed().as_millis() as f64;
        println!("{connections} connections with pieces of 100 ms: {:.3} places, each of the others {:.3}; fair is {:.3}", of(&one), of(&others) / 6.0, 2.0 / 7.0);
        all.push(of(&one));
    }
    assert!(all.iter().all(|had| (0.7..1.4).contains(&(had * 3.5))), "{all:?}");
}

/// Two places and one customer alone: a long sort, and small pieces on another connection. After three seconds twelve others come, who always
/// ask. The sort's time was nobody's loss until then: whoever has it goes on as one of thirteen, and isn't the last until each of the others
/// had three seconds. (Places are held by sleeping.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_piece_from_before_owes_nothing() {
    let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
    let hold = |owner: String, piece: Duration, times: usize| {
        let (runs, over, all) = (cores.runs(&Who::new(&owner, "d")), over.clone(), Arc::new(std::sync::Mutex::new(vec![])));
        let told = all.clone();
        tokio::spawn(async move {
            for _ in 0..times {
                if over.load(SeqCst) {
                    break;
                }
                let place = runs.beside().await;
                all.lock().unwrap().push(Instant::now());
                tokio::time::sleep(piece).await;
                drop(place);
            }
        });
        told
    };
    hold("one".into(), Duration::from_millis(3300), 1);
    let small = hold("one".into(), 10 * MS, usize::MAX);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let came = Instant::now();
    let others: Vec<_> = (0..24).map(|n| hold(format!("o{}", n % 12), 10 * MS, usize::MAX)).collect();
    tokio::time::sleep(Duration::from_secs(8)).await;
    over.store(true, SeqCst);
    let mut at: Vec<_> = small.lock().unwrap().iter().filter(|t| **t > came).map(|t| t.duration_since(came)).collect();
    at.push(came.elapsed());
    let longest = at.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(at[0]).max(at[0]);
    let each = others.iter().map(|o| o.lock().unwrap().len()).sum::<usize>() / 12;
    println!("in 8 s beside twelve others: {} small pieces, each of the others {each}; the longest time without one {longest:?}", at.len() - 1);
    // (The 0.3 s that it had beside them are twelve times that for the others, on two places.)
    assert!(longest < Duration::from_millis(3500), "{longest:?}");
}

/// One statement in slices of 5 ms beside six customers with two connections each in pieces of 100 ms: what it gets with so many places.
/// Everybody sleeps, so what the machine's processors do plays no part in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "a measurement"]
async fn a_statement_beside_long_pieces_by_places() {
    for places in [2, 4, 8] {
        let (cores, over) = (Cores::new(places), Arc::new(AtomicBool::new(false)));
        for n in 0..12 {
            let (runs, over) = (cores.runs(&Who::new(&format!("o{}", n % 6), "d")), over.clone());
            tokio::spawn(async move {
                while !over.load(SeqCst) {
                    let _place = runs.beside().await;
                    tokio::time::sleep(100 * MS).await;
                }
            });
        }
        let (one, began) = (statement(&cores, "one", &over), Instant::now());
        tokio::time::sleep(Duration::from_secs(6)).await;
        over.store(true, SeqCst);
        println!("{places} places: {:.3} of one, fair is {:.3}", one.load(SeqCst) as f64 / began.elapsed().as_millis() as f64, (places as f64 / 7.0).min(1.0));
    }
}

/// Holds a place for `piece` again and again, with a pause after each. (It sleeps.) What it had, and the longest that it waited.
fn holds(cores: &Arc<Cores>, who: &Who, piece: u64, pause: u64, over: &Arc<AtomicBool>) -> Arc<[AtomicUsize; 2]> {
    let (runs, over, told) = (cores.runs(who), over.clone(), Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]));
    let mine = told.clone();
    tokio::spawn(async move {
        while !over.load(SeqCst) {
            let asked = Instant::now();
            let mut asks = std::pin::pin!(runs.beside());
            // (A wait counts before it's over: it may never be.)
            let place = loop {
                let place = tokio::time::timeout(Duration::from_millis(20), &mut asks).await;
                mine[1].fetch_max(asked.elapsed().as_millis() as usize, SeqCst);
                if let Ok(place) = place {
                    break place;
                }
            };
            let since = Instant::now();
            tokio::time::sleep(Duration::from_millis(piece)).await;
            drop(place);
            mine[0].fetch_add(since.elapsed().as_millis() as usize, SeqCst);
            if pause > 0 {
                tokio::time::sleep(Duration::from_millis(pause)).await;
            }
        }
    });
    told
}

/// Two places. One customer has a full plan and one or two connections in slices of 5 ms (with two, one always waits); twelve others have small plans and long pieces, on two
/// connections each. A quarter's plan is a quarter's time: the one has as much as the plans say, whatever theirs count for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement"]
async fn a_full_plan_beside_small_ones() {
    let mut all = tokio::task::JoinSet::new();
    for (connections, percent) in [(1, 100), (1, 50), (1, 25), (2, 25)] {
        for piece in [20, 60, 150, 300, 1000] {
            all.spawn(async move {
                let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
                let small: Vec<_> = (0..24).map(|n| holds(&cores, &Who::new(&format!("o{}", n % 12), "d").with_percent(percent), piece, 0, &over)).collect();
                let one: Vec<_> = (0..connections).map(|_| holds(&cores, &Who::new("one", "d"), 5, 0, &over)).collect();
                tokio::time::sleep(Duration::from_secs(4)).await;
                let sum = |all: &[Arc<[AtomicUsize; 2]>]| all.iter().map(|h| h[0].load(SeqCst)).sum::<usize>() as f64;
                let (was, others, began) = (sum(&one), sum(&small), Instant::now());
                tokio::time::sleep(Duration::from_secs(30)).await;
                let ms = began.elapsed().as_millis() as f64;
                let had = ((sum(&one) - was) / ms, (sum(&small) - others) / ms / 12.0);
                over.store(true, SeqCst);
                let fair = 2.0 / (1.0 + 12.0 * f64::from(percent) / 100.0);
                (connections, percent, piece, had.0, had.1, fair)
            });
        }
    }
    let mut all = all.join_all().await;
    all.sort_by_key(|a| (a.0, 100 - a.1, a.2));
    for (connections, percent, piece, one, other, fair) in all {
        println!("PLANS {connections} connections beside {percent:3} %, pieces of {piece:4} ms: the full plan has {one:.2} places, each other {other:.3}; fair is {fair:.2}: {:.2} of it", one / fair);
    }
}

/// Two places, and a busy customer with small pieces. Six others ask for little, but always again; then each begins something with eight
/// connections. Whether somebody makes long pieces besides, on purpose, for that: the longest that the busy one's commands wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement"]
async fn long_pieces_on_purpose_and_then_many_at_once() {
    let mut all = tokio::task::JoinSet::new();
    for (on_purpose, begin) in [(0, 1), (0, 6), (150, 1), (150, 6), (400, 6)] {
      all.spawn(async move {
        let (cores, before, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let busy: Vec<_> = (0..3).map(|_| holds(&cores, &Who::new("busy", "d"), 5, 0, &over)).collect();
        for n in 0..6 {
            holds(&cores, &Who::new(&format!("s{n}"), "d"), 2, 30, &before);
        }
        if on_purpose > 0 {
            holds(&cores, &Who::new("s0", "d"), on_purpose, 40, &before);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let was = busy.iter().map(|b| b[1].swap(0, SeqCst)).max().unwrap();
        before.store(true, SeqCst);
        for n in 0..8 * begin {
            holds(&cores, &Who::new(&format!("s{}", n % begin), "d"), 5, 0, &over);
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        over.store(true, SeqCst);
        format!("BURST pieces of {on_purpose:3} ms on purpose: the busy one waited {was} ms at most before, {} ms after {begin} began at once", busy.iter().map(|b| b[1].load(SeqCst)).max().unwrap())
      });
    }
    let mut all = all.join_all().await;
    all.sort();
    all.iter().for_each(|a| println!("{a}"));
}

/// Two places, and four statements in slices of 5 ms on a runtime with threads to spare. A place is given back on one thread, which goes on
/// in a long piece of its own; the others' places go on their way all the time. What the four have while that thread is busy, and before.
/// (Everybody sleeps on their thread.)
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn one_busy_thread_doesnt_take_a_place_from_the_others() {
    let mut all = vec![];
    for places in [2, 4] {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(places + 4).enable_all().build().unwrap();
        let (cores, over) = (Cores::new(places), Arc::new(AtomicBool::new(false)));
        // (Its connection stays: when the last one goes something else is spawned, and that makes way for the task.)
        let gives = cores.runs(&Who::new("gives", "d"));
        let place = gives.beside().await;
        let four: Vec<_> = {
            let _in = runtime.enter();
            (0..2 * places).map(|n| statement(&cores, &format!("o{n}"), &over)).collect()
        };
        let sum = || four.iter().map(|s| s.load(SeqCst)).sum::<usize>();
        tokio::time::sleep(300 * MS).await;
        // The one that is given back there has its task in this thread's own slot, from where nobody else takes it.
        let busy = runtime.spawn(async move {
            drop(place);
            std::thread::sleep(Duration::from_secs(2));
        });
        tokio::time::sleep(50 * MS).await;
        let (was, began) = (sum(), Instant::now());
        tokio::time::sleep(1800 * MS).await;
        let beside = (sum() - was) as f64 / began.elapsed().as_millis() as f64;
        busy.await.unwrap();
        tokio::time::sleep(100 * MS).await;
        let (was, began) = (sum(), Instant::now());
        tokio::time::sleep(1500 * MS).await;
        let after = (sum() - was) as f64 / began.elapsed().as_millis() as f64;
        over.store(true, SeqCst);
        tokio::time::sleep(100 * MS).await;
        println!("{places} places: the statements have {beside:.2} of them while a thread is busy, {after:.2} afterwards");
        all.push((places, beside, after));
        runtime.shutdown_background();
    }
    assert!(all.iter().all(|(_, beside, after)| *beside > after * 0.85), "(places, had while a thread was busy, had afterwards): {all:?}");
}
