//! rv-wire: what those cost that find the queue full and ask again every 50 ms, as `Counted::turn` does (mysql-server).

use budget::{Budget, Share, Who};
use std::time::Duration;
use tokio::time::Instant;

/// User and system time of this process in clock ticks (100 a second).
fn ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let of: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    of[11].parse::<u64>().unwrap() + of[12].parse::<u64>().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_asks_again_costs_next_to_nothing() {
    for clients in [200, 1000] {
        // One of them has all of it, and says so with a header.
        let b = Budget::of_parts(Share { node: 1000, owner: 1000, database: 1000 }, 1);
        let who = Who::new("db", "db");
        let first = b.take(&who, 1000).unwrap();
        let (cpu, began) = (ticks(), std::time::Instant::now());
        let until = Instant::now() + Duration::from_secs(5);
        let all: Vec<_> = (0..clients).map(|_| {
            let (b, who) = (b.clone(), who.clone());
            tokio::spawn(async move {
                while b.wait(&who, 100, until).await.is_err() && Instant::now() < until {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
        }).collect();
        for t in all {
            t.await.unwrap();
        }
        println!("{clients} wait for 5 s: {} ms of CPU in {:?}", (ticks() - cpu) * 10, began.elapsed());
        drop(first);
    }
}
