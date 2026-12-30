//! rv-wire: many customers who wait, compute, sort, ask for little, are given up and change their plan, all at once.

use budget::Who;
use budget::cores::{Cores, Gate, Timed};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

fn compute(d: Duration) {
    let began = Instant::now();
    while began.elapsed() < d {
        std::hint::spin_loop();
    }
}

/// 60 customers with one to eight databases and three plans, 400 connections, two places. Whoever only computes has their share, whatever
/// the others do; everything comes to an end; and nothing is kept of those who have gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_who_do_everything_at_once() {
    const OWNERS: usize = 60;
    let cores = Cores::new(2);
    let (began, run) = (Instant::now(), Duration::from_secs(20));
    let had: Arc<Vec<AtomicU64>> = Arc::new((0..OWNERS).map(|_| AtomicU64::new(0)).collect());
    let ended = Arc::new(AtomicUsize::new(0));
    let mut all = vec![];
    for n in 0..400usize {
        let (cores, had, ended) = (cores.clone(), had.clone(), ended.clone());
        all.push(tokio::spawn(async move {
            let o = n % OWNERS;
            let mut seed = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut dice = move |of: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % of };
            // (The first ten only compute, all of them for the whole plan.)
            let steady = o < 10;
            let percent = |d: u64| if steady { 100 } else { [100, 50, 10][d as usize] };
            let who = |p: u8| Who::new(&format!("o{o}"), &format!("d{o}-{}", n / OWNERS % (1 + o % 8))).with_percent(p);
            let mut runs = cores.runs(&who(percent(dice(3))));
            while began.elapsed() < run {
                if !steady && dice(5) == 0 {
                    runs = cores.runs(&who(percent(dice(3))));
                }
                let kind = if steady { 0 } else { dice(6) };
                let (its, had) = (runs.clone(), had.clone());
                let command = async move {
                    let inner = its.clone();
                    let work = std::pin::pin!(async {
                        let piece = |ms: u64| {
                            compute(Duration::from_millis(ms));
                            had[o].fetch_add(ms, Relaxed);
                        };
                        match kind {
                            0 | 1 => for _ in 0..6 {
                                piece(3);
                                tokio::task::yield_now().await;
                            },
                            2 => {
                                let place = inner.beside().await;
                                tokio::task::spawn_blocking(move || { compute(Duration::from_millis(4)); drop(place) }).await.unwrap();
                            }
                            3 => tokio::task::block_in_place(|| for _ in 0..4 {
                                piece(4);
                                inner.go_on(|| Ok::<_, ()>(())).unwrap();
                            }),
                            // It's told what it had, more or less than it looked.
                            4 => inner.beside().await.end(Duration::from_millis(n as u64 % 9)),
                            _ => compute(Duration::from_micros(200)),
                        }
                    });
                    Timed::new(&its, None, Gate::new(&its, work)).await;
                };
                let mut task = tokio::spawn(command);
                if !steady && dice(4) == 0 {
                    tokio::time::sleep(Duration::from_millis(dice(400))).await;
                    task.abort();
                }
                let over = tokio::time::timeout(Duration::from_secs(40), &mut task).await;
                assert!(over.is_ok(), "customer {o}, kind {kind}: 40 s and no end; somebody waits: {}", cores.wanted());
                ended.fetch_add(1, Relaxed);
            }
        }));
    }
    for t in all {
        t.await.unwrap();
    }
    let steady: Vec<u64> = had[..10].iter().map(|h| h.load(Relaxed)).collect();
    println!("MANY {} commands in {:.1?}; those who only compute had {steady:?} ms", ended.load(Relaxed), began.elapsed());
    let (least, most) = (steady.iter().min().unwrap(), steady.iter().max().unwrap());
    assert!(least * 2 > *most, "{steady:?}");
    let gone = Instant::now();
    while !cores.is_empty() {
        assert!(gone.elapsed() < Duration::from_secs(15), "something is kept of who has gone");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("MANY nothing is kept {:.1?} after the last one", gone.elapsed());
}
