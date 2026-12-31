//! Who gets the next connection when the process has all it may have (`code_sql::limit_connections`): whoever waited for longest, whichever
//! pool it's for. Its own binary, as the cap is per process. Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::{ConnectionLimit, Db, PgOptions, params};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Barrier, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

static TURN: Mutex<()> = Mutex::new(());

const MS: Duration = Duration::from_millis(1);

/// `n` pools, that may have `cap` connections together.
fn pools(cap: usize, n: usize, options: PgOptions) -> Option<(MutexGuard<'static, ()>, Vec<Db>)> {
    limited(cap, n, options).map(|(turn, _, pools)| (turn, pools))
}

fn limited(cap: usize, n: usize, options: PgOptions) -> Option<(MutexGuard<'static, ()>, ConnectionLimit, Vec<Db>)> {
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty())?;
    let limit = code_sql::limit_connections(&url, cap).unwrap();
    let all = (0..n).map(|i| Db::connect(&url, &format!("t_line_{}_{i}", std::process::id()), options.clone()).unwrap()).collect();
    Some((turn, limit, all))
}

fn asks(db: &Db, ms: i64) -> code_sql::Result<i64> {
    db.query_row("SELECT 1 FROM (SELECT pg_sleep(?)) s", params![ms as f64 / 1000.0], |r| r.get::<_, i64>(0))
}

/// A pool that is asked without a break doesn't keep its connection from one that is asked once.
#[test]
fn a_busy_pool_lets_others_in() {
    let Some((_turn, pools)) = pools(1, 2, PgOptions::default()) else { return };
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while !done.load(SeqCst) {
                    asks(&pools[0], 2).unwrap();
                }
            });
        }
        let mut longest = Duration::ZERO;
        for _ in 0..10 {
            std::thread::sleep(30 * MS);
            let began = Instant::now();
            let got = asks(&pools[1], 0);
            longest = longest.max(began.elapsed());
            if got.is_err() {
                break;
            }
        }
        done.store(true, SeqCst);
        println!("a pool that was asked now and then waited {longest:?} at most");
        assert!(longest < 1_000 * MS, "{longest:?}");
    });
}

/// Many pools, few connections: nobody waits for much longer than the others.
#[test]
fn nobody_waits_for_long_among_many() {
    let Some((_turn, pools)) = pools(3, 13, PgOptions::default()) else { return };
    let (began, spread) = (Instant::now(), 4_000 * MS);
    let all: Vec<(usize, Duration)> = std::thread::scope(|s| {
        let each = |i: usize| {
            let db = &pools[i % 13];
            s.spawn(move || {
                let (mut n, mut longest) = (0, Duration::ZERO);
                while began.elapsed() < spread {
                    let at = Instant::now();
                    asks(db, 3).unwrap();
                    (n, longest) = (n + 1, longest.max(at.elapsed()));
                }
                (n, longest)
            })
        };
        let threads: Vec<_> = (0..26).map(each).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let (asked, longest) = (all.iter().map(|a| a.0).sum::<usize>(), all.iter().map(|a| a.1).max().unwrap());
    println!("{asked} questions in {spread:?}, the longest took {longest:?}; each thread asked {} to {}", all.iter().map(|a| a.0).min().unwrap(), all.iter().map(|a| a.0).max().unwrap());
    assert!(longest < 1_000 * MS, "{longest:?}");
}

/// Whoever has a connection already and needs another goes before those who wait for what they have.
#[test]
fn who_has_one_already_goes_first() {
    let options = PgOptions { acquire_timeout: Duration::from_secs(4), max_connections: 2, ..Default::default() };
    let Some((_turn, pools)) = pools(2, 3, options) else { return };
    let (both_have, waits) = (Barrier::new(2), Barrier::new(3));
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            pools[0].read::<_, code_sql::Error>(|_| {
                both_have.wait();
                waits.wait();
                std::thread::sleep(300 * MS);
                let began = Instant::now();
                asks(&pools[1], 1)?;
                Ok(began.elapsed())
            })
        });
        s.spawn(|| {
            pools[0].read::<_, code_sql::Error>(|_| {
                both_have.wait();
                waits.wait();
                std::thread::sleep(600 * MS);
                Ok(())
            })
        });
        // It waits before the first one does, and keeps what it gets for long.
        let third = s.spawn(|| {
            waits.wait();
            asks(&pools[2], 1_500)
        });
        let waited = first.join().unwrap().unwrap();
        assert!(waited < 1_000 * MS, "{waited:?}: it stood behind somebody who waited for what it had");
        third.join().unwrap().unwrap();
    });
}

/// Somebody who gives up leaves what was theirs to the next.
#[test]
fn who_gives_up_leaves_it_to_the_next() {
    let Some((_turn, mut all)) = pools(1, 2, PgOptions::default()) else { return };
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).unwrap();
    all.push(Db::connect(&url, &format!("t_line_{}_brief", std::process::id()), PgOptions { acquire_timeout: 500 * MS, ..Default::default() }).unwrap());
    // Each time the brief one's patience ends about when the connection comes back.
    for off in [-20i64, -5, -1, 0, 1, 5, 20] {
        let has = Barrier::new(3);
        std::thread::scope(|s| {
            s.spawn(|| {
                all[0].read::<_, code_sql::Error>(|_| {
                    has.wait();
                    std::thread::sleep(Duration::from_millis((500 + off) as u64));
                    Ok(())
                })
                .unwrap()
            });
            s.spawn(|| {
                has.wait();
                _ = asks(&all[2], 0);
            });
            has.wait();
            std::thread::sleep(50 * MS);
            let began = Instant::now();
            asks(&all[1], 0).unwrap();
            assert!(began.elapsed() < 700 * MS, "{off}: {:?}", began.elapsed());
        });
    }
}

/// Whoever stands in line gets it in their turn: while one waits no other gets it again and again. (Counted in turns, not in time.)
#[test]
fn each_gets_it_in_turn() {
    let Some((_turn, pools)) = pools(1, 12, PgOptions::default()) else { return };
    let (served, began) = (Mutex::new(Vec::new()), Instant::now());
    std::thread::scope(|s| {
        for (i, db) in pools.iter().enumerate() {
            let served = &served;
            s.spawn(move || {
                while began.elapsed() < 4_000 * MS {
                    db.read::<_, code_sql::Error>(|c| {
                        let mut served = served.lock().unwrap();
                        // (A pool keeps its connection for a while: that's one turn.)
                        if served.last() != Some(&i) {
                            served.push(i);
                        }
                        drop(served);
                        c.query_row("SELECT 1 FROM (SELECT pg_sleep(0.001)) s", (), |r| r.get::<_, i64>(0))
                    })
                    .unwrap();
                }
            });
        }
    });
    let served = served.into_inner().unwrap();
    let mut most = 0;
    for i in 0..pools.len() {
        let of: Vec<usize> = (0..served.len()).filter(|n| served[*n] == i).collect();
        for between in of.windows(2) {
            let mut times = vec![0; pools.len()];
            served[between[0] + 1..between[1]].iter().for_each(|o| times[*o] += 1);
            most = most.max(times.into_iter().max().unwrap());
        }
    }
    println!("{} turns; while one waited another had {most} at most", served.len());
    assert!(served.len() > 100, "{} turns", served.len());
    assert!(most <= 3, "another had {most} turns while one waited");
}

/// Once the first has theirs the next one is served at once, not when it happens to look again.
#[test]
fn the_next_is_woken() {
    const N: usize = 8;
    let Some((_turn, pools)) = pools(N, N + 1, PgOptions::default()) else { return };
    let hold = |of: &dyn Fn(usize) -> usize| {
        let (all_have, began) = (Barrier::new(N), Instant::now());
        std::thread::scope(|s| {
            let each: Vec<_> = (0..N).map(|i| (&pools[of(i)], &all_have)).collect();
            for (db, all_have) in each {
                s.spawn(move || {
                    db.read::<_, code_sql::Error>(|_| {
                        all_have.wait();
                        Ok(())
                    })
                    .unwrap()
                });
            }
        });
        began.elapsed()
    };
    // All of them are the first pool's, and idle. Then each other pool wants one, and nobody gives one back until all have theirs.
    hold(&|_| 0);
    let took = hold(&|i| i + 1);
    println!("{N} pools had theirs after {took:?}");
    // (It takes a few ms, and some 300 if each looks by itself.)
    assert!(took < 150 * MS, "{took:?}");
}

/// One that comes back just as the last who waited gets another isn't left lying: with a smaller share it would be in the way for good.
#[test]
fn none_is_left_over() {
    // (None goes to another pool: whoever waits closes the first one that comes back, and logs in in its place.)
    let Some((_turn, limit, pools)) = limited(2, 2, PgOptions { hands_on_for: Duration::ZERO, ..Default::default() }) else { return };
    // The second has to come back after the first was taken, and before its socket is closed: in the middle of the first ms or so.
    for apart in (0..24).map(|n| Duration::from_micros(n * 60)) {
        limit.resize(2);
        let (both, got, done) = (Barrier::new(3), Barrier::new(2), Barrier::new(2));
        std::thread::scope(|s| {
            let (both, got, done) = (&both, &got, &done);
            let lease = |back: mpsc::Receiver<()>| {
                let db = &pools[0];
                s.spawn(move || {
                    db.read::<_, code_sql::Error>(|_| {
                        both.wait();
                        back.recv().unwrap();
                        Ok(())
                    })
                    .unwrap()
                })
            };
            let ((one, first), (two, second)) = (mpsc::channel(), mpsc::channel());
            lease(first);
            lease(second);
            both.wait();
            let other = &pools[1];
            s.spawn(move || {
                other
                    .read::<_, code_sql::Error>(|_| {
                        got.wait();
                        done.wait();
                        Ok(())
                    })
                    .unwrap()
            });
            std::thread::sleep(150 * MS);
            one.send(()).unwrap();
            std::thread::sleep(apart);
            two.send(()).unwrap();
            got.wait();
            let (tell, told) = mpsc::channel();
            let limit = &limit;
            s.spawn(move || {
                limit.resize(1);
                tell.send(())
            });
            let resized = told.recv_timeout(2_000 * MS);
            done.wait();
            assert!(resized.is_ok(), "{apart:?} apart: one is still open that nobody has");
        });
    }
}
