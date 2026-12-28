//! rv-wire: working time: what is told is what the processor did, for whoever did it.

use budget::Who;
use budget::cores::{Cores, Gate, Runs, Tells, Timed};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);

fn clock() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// So much of the processor's time, whatever passes meanwhile. What it really was, in microseconds.
fn compute(d: Duration) -> u64 {
    let began = clock();
    while clock() - began < d {
        std::hint::spin_loop();
    }
    (clock() - began).as_micros() as u64
}

fn told() -> (Arc<AtomicU64>, Tells) {
    let sum = Arc::new(AtomicU64::new(0));
    let its = sum.clone();
    (sum, Arc::new(move |t: Duration| _ = its.fetch_add(t.as_micros() as u64, SeqCst)))
}

/// Commands of 4 ms without a pause, and of 40 with one every 5, on a machine whose processors others want as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_machine_makes_no_commands_dearer() {
    let mut all = vec![];
    for others in [0, 3] {
        let over = Arc::new(AtomicBool::new(false));
        let threads = others * std::thread::available_parallelism().unwrap().get();
        let busy: Vec<_> = (0..threads).map(|_| { let over = over.clone(); std::thread::spawn(move || while !over.load(SeqCst) { std::hint::spin_loop() }) }).collect();
        let cores = Cores::of_machine();
        for (name, steps, each) in [("4 ms at once", 1, 4 * MS), ("40 ms in eight pieces", 8, 5 * MS)] {
            let ((sum, tells), did) = (told(), Arc::new(AtomicU64::new(0)));
            let (began, mut tasks) = (Instant::now(), vec![]);
            for n in 0..4 {
                let runs = cores.runs(&Who::new(&format!("o{n}"), "d"));
                runs.tell(&tells);
                let did = did.clone();
                tasks.push(tokio::spawn(async move {
                    while began.elapsed() < Duration::from_secs(4) {
                        let work = std::pin::pin!(async {
                            for _ in 0..steps {
                                did.fetch_add(compute(each), SeqCst);
                                tokio::task::yield_now().await;
                            }
                        });
                        Timed::new(&runs, None, Gate::new(&runs, work)).await;
                        tokio::time::sleep(MS).await;
                    }
                }));
            }
            for t in tasks {
                t.await.unwrap();
            }
            let times = sum.load(SeqCst) as f64 / did.load(SeqCst) as f64;
            println!("{threads} other threads, commands of {name}: {times:.2} times what they had is told");
            all.push((threads, name, times));
        }
        over.store(true, SeqCst);
        busy.into_iter().for_each(|b| b.join().unwrap());
    }
    assert!(all.iter().all(|a| (0.8..1.25).contains(&a.2)), "{all:.2?}");
}

/// Commands that are dropped anywhere, sort beside, call for long, send, and panic: all that they had is told, and once.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn everything_is_told_once() {
    let cores = Cores::new(2);
    let ((sum, tells), did) = (told(), Arc::new(AtomicU64::new(0)));
    let began = Instant::now();
    let mut all = vec![];
    for n in 0..12u64 {
        let (cores, tells, did) = (cores.clone(), tells.clone(), did.clone());
        all.push(tokio::spawn(async move {
            let mut seed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut dice = |of: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % of };
            let mut runs: Arc<Runs> = cores.runs(&Who::new(&format!("o{}", n % 3), &format!("d{n}")));
            runs.tell(&tells);
            while began.elapsed() < Duration::from_secs(10) {
                if dice(6) == 0 {
                    runs = cores.runs(&Who::new(&format!("o{}", n % 3), &format!("d{n}")));
                    runs.tell(&tells);
                }
                let only = std::env::var("ROLL_HOW").ok().map(|h| h.parse::<u64>().unwrap());
                let (its, sums, how, wait) = (runs.clone(), did.clone(), only.unwrap_or(dice(6)), Duration::from_micros(dice(60_000)));
                let command = async move {
                    let inner = its.clone();
                    let work = std::pin::pin!(async {
                        for step in 0..6 {
                            sums.fetch_add(compute(3 * MS), SeqCst);
                            match how {
                                0 => {
                                    let place = inner.beside().await;
                                    let sums = sums.clone();
                                    tokio::task::spawn_blocking(move || place.run(|| sums.fetch_add(compute(8 * MS), SeqCst))).await.unwrap();
                                }
                                1 => tokio::task::block_in_place(|| {
                                    for _ in 0..3 {
                                        sums.fetch_add(compute(10 * MS), SeqCst);
                                        inner.go_on(|| Ok::<_, ()>(())).unwrap();
                                    }
                                }),
                                2 => _ = inner.apart(async { compute(5 * MS) }).await,
                                3 => tokio::task::block_in_place(|| inner.waits(|| std::thread::sleep(3 * MS))),
                                4 if step == 3 => panic!("on purpose"),
                                _ => tokio::time::sleep(MS).await,
                            }
                            tokio::task::yield_now().await;
                        }
                    });
                    Timed::new(&its, None, Gate::new(&its, work)).await;
                };
                let task = tokio::spawn(command);
                if dice(3) == 0 {
                    tokio::time::sleep(wait).await;
                    task.abort();
                }
                let mut task = task;
                if tokio::time::timeout(Duration::from_secs(15), &mut task).await.is_err() {
                    println!("client {n}, kind {how}: 15 s and no end; somebody waits for a place: {}", cores.wanted());
                    return;
                }
            }
        }));
    }
    for t in all {
        t.await.unwrap();
    }
    // (A sort that nobody waits for any more goes on to its end.)
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (sum, did) = (sum.load(SeqCst) as f64 / 1e6, did.load(SeqCst) as f64 / 1e6);
    println!("they had {did:.3} s of the processor, and {sum:.3} s is told");
    assert!((0.9..1.15).contains(&(sum / did)), "{sum} of {did}");
}

/// How fine the processor's clock is here.
#[test]
fn how_fine_the_clock_is() {
    let (began, mut steps, mut last) = (Instant::now(), vec![], clock());
    while began.elapsed() < Duration::from_millis(500) {
        let now = clock();
        if now != last {
            steps.push(now - last);
            last = now;
        }
    }
    steps.sort();
    println!("{} steps in 500 ms, half of them under {:?}, the largest {:?}", steps.len(), steps[steps.len() / 2], steps.last().unwrap());
}

/// A thread that has no processor for 20 ms, as when others have them all: a command's time by the processor's clock is none.
#[tokio::test]
async fn a_thread_without_a_processor_does_no_work() {
    let cores = Cores::new(1);
    let mut all = vec![];
    for (name, first) in [("in its first piece", false), ("later", true)] {
        let (sum, tells) = told();
        let runs = cores.runs(&Who::new("o", name));
        runs.tell(&tells);
        for _ in 0..10 {
            let work = std::pin::pin!(async {
                if first {
                    compute(2 * MS);
                    tokio::task::yield_now().await;
                }
                std::thread::sleep(20 * MS);
            });
            Timed::new(&runs, None, Gate::new(&runs, work)).await;
        }
        drop(runs);
        println!("10 times 20 ms without a processor {name}: {} ms are told", sum.load(SeqCst) / 1000);
        all.push(sum.load(SeqCst) / 1000);
    }
    assert!(all.iter().all(|ms| *ms < 60), "{all:?}");
}
