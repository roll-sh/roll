//! What commits cost and how long they take on a modelled S3 (25 ms ± 10 a request, us-east-1's
//! prices), by how many databases are busy. Time is virtual, so the CPU's part isn't in it.
//!
//! `cargo run -p tenant-log --example cost [-- <uploads at a time> [<slow, in 100> [<burst>]]]`

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use rand::Rng;
use std::time::Duration;
use tenant_log::*;
use tokio::time::Instant;

const PUT: f64 = 0.005 / 1000.0;
const GET: f64 = 0.0004 / 1000.0;

fn dollars(a: Stats, b: Stats) -> f64 {
    (b.puts - a.puts + b.lists - a.lists) as f64 * PUT + (b.gets - a.gets) as f64 * GET
}

fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<usize>().expect("a number"));
    let (window, slow) = (args.next().unwrap_or(Tuning::DEFAULT.window), args.next().unwrap_or(0));
    let burst = args.next().map_or(Tuning::DEFAULT.burst, |n| (n as f64, n as f64 / 2.0));
    Tuning { window, burst, ..Tuning::DEFAULT }.set();
    println!("{window} uploads at a time, {slow} in 100 of them take 250 ms");
    println!("| databases | each commits every | commits/s | p50 | p99 | uploads/s | $ a million commits |");
    println!("| ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (n, every) in [(1, 0), (1, 1000), (1, 10_000), (100, 0), (100, 1000), (100, 10_000), (10_000, 1000), (10_000, 60_000)] {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        rt.block_on(row(n, every, slow));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    rt.block_on(in_a_row());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    rt.block_on(wake());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    rt.block_on(load(slow));
}

/// One database takes in as much as it can, beside a hundred that commit once a second. Everything
/// about size is a 50th of what it is on S3 (80 MB/s a request), for the test bucket's sake.
async fn load(slow: usize) {
    let b = Bucket::new(9, Faults::default());
    let d = LogConfig::default();
    let log = Log::start("n", b.objects(), LogConfig { flush_bytes: d.flush_bytes / 50, max_pending_bytes: d.max_pending_bytes / 50, ..d }).await.unwrap();
    let mut open = Vec::new();
    for i in 0..=100 {
        log.create(&format!("kv/{i}"), state(0, &[]), Duration::ZERO).await.unwrap();
        open.push(log.open(&format!("kv/{i}")).await.unwrap().tenant);
    }
    *b.faults.lock() = Faults { slow: slow as f64 / 100.0, speed: 80_000_000 / 50, ..s3() };
    let (big, end) = (open.pop().unwrap(), Instant::now() + Duration::from_secs(10));
    let loading = async {
        let (mut page, mut last) = (vec![0u8; 4096], 0);
        while Instant::now() < end {
            rand::thread_rng().fill(&mut page[..]);
            big.ready().await.unwrap();
            last = big.append(&[&page]).unwrap();
        }
        big.durable(last).await.unwrap();
        last * 4096
    };
    let small = futures::future::join_all(open.iter().map(|t| async move {
        let mut times = Vec::new();
        while Instant::now() < end {
            tokio::time::sleep(Duration::from_secs_f64(rand::thread_rng().gen_range(0.5..1.5))).await;
            let began = Instant::now();
            t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
            times.push(began.elapsed());
        }
        times
    }));
    let (bytes, times) = futures::join!(loading, small);
    let mut times = times.concat();
    times.sort();
    println!("a load beside 100 small databases: {} MB/s, the small ones' commits p50 {} ms, p99 {} ms", bytes * 50 / 10_000_000, times[times.len() / 2].as_millis(), times[times.len() * 99 / 100].as_millis());
}

fn s3() -> Faults {
    Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(10), ..Default::default() }
}

async fn row(n: usize, every: u64, slow: usize) {
    let b = Bucket::new(7, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig::default()).await.unwrap();
    let mut open = Vec::new();
    for i in 0..n {
        log.create(&format!("kv/{i}"), state(0, &[]), Duration::ZERO).await.unwrap();
        open.push(log.open(&format!("kv/{i}")).await.unwrap().tenant);
    }
    // Past the first commits of a wake, which go into the manifests one by one.
    for t in &open {
        for _ in 0..3 {
            t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
        }
    }
    *b.faults.lock() = Faults { slow: slow as f64 / 100.0, ..s3() };
    if every == 0 {
        // Until what the node had to spare is spent: this is about hours.
        let end = Instant::now() + Duration::from_secs(270);
        futures::future::join_all(open.iter().take(2).map(|t| async move {
            while Instant::now() < end {
                t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
            }
        }))
        .await;
    }
    let took = Duration::from_secs(if every >= 10_000 { 120 } else { 20 });
    let (before, end) = (log.stats(), Instant::now() + took);
    let mut times: Vec<Duration> = futures::future::join_all(open.iter().map(|t| async move {
        let mut times = Vec::new();
        let think = |f: f64| Duration::from_secs_f64(every as f64 / 1000.0 * f);
        tokio::time::sleep(think(rand::thread_rng().gen_range(0.0..1.0))).await;
        while Instant::now() < end {
            let began = Instant::now();
            t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
            times.push(began.elapsed());
            tokio::time::sleep(think(rand::thread_rng().gen_range(0.5..1.5))).await;
        }
        times
    }))
    .await
    .concat();
    let after = log.stats();
    times.sort();
    let (commits, secs) = (times.len(), took.as_secs_f64());
    let every = if every == 0 { "at once".into() } else { format!("{} s", every / 1000) };
    println!(
        "| {n} | {every} | {:.1} | {} ms | {} ms | {:.1} | {:.3} |",
        commits as f64 / secs,
        times[commits / 2].as_millis(),
        times[commits * 99 / 100].as_millis(),
        (after.puts - before.puts) as f64 / secs,
        dollars(before, after) / commits as f64 * 1e6
    );
}

/// Clients that wait for each commit before the next, on a node that was quiet: a migration, a seed.
async fn in_a_row() {
    for (n, commits) in [(1, 100), (1, 500), (1, 5000), (1, 10_000), (100, 500)] {
        let b = Bucket::new(10, s3());
        let log = Log::start("n", b.objects(), LogConfig::default()).await.unwrap();
        let mut open = Vec::new();
        for i in 0..n {
            log.create(&format!("kv/{i}"), state(0, &[]), Duration::ZERO).await.unwrap();
            open.push(log.open(&format!("kv/{i}")).await.unwrap().tenant);
        }
        let (before, began) = (log.stats(), Instant::now());
        futures::future::join_all(open.iter().map(|t| async move {
            for _ in 0..commits {
                t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
            }
        }))
        .await;
        println!("{n} at once, {commits} commits in a row each: {:.1} s, ${:.2} a million", began.elapsed().as_secs_f64(), dollars(before, log.stats()) / (n * commits) as f64 * 1e6);
    }
}

/// A sleeping database is asked for one commit, and sleeps again; and one is taken from a dead node.
async fn wake() {
    let b = Bucket::new(8, s3());
    let log = Log::start("n", b.objects(), LogConfig::default()).await.unwrap();
    log.create("kv/a", state(0, &[]), Duration::from_secs(86_400)).await.unwrap();
    let (n, before, began) = (50, log.stats(), Instant::now());
    for _ in 0..n {
        let t = log.open("kv/a").await.unwrap().tenant;
        t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
        t.close().await.unwrap();
    }
    println!("wake, commit, sleep: {} ms, ${:.2} a million", began.elapsed().as_millis() / n, dollars(before, log.stats()) / n as f64 * 1e6);
    let (before, began) = (log.stats(), Instant::now());
    for _ in 0..n {
        log.open("kv/a").await.unwrap().tenant.close().await.unwrap();
    }
    println!("wake, read, sleep: {} ms, ${:.2} a million", began.elapsed().as_millis() / n, dollars(before, log.stats()) / n as f64 * 1e6);
    for commits in [2, 3, 5, 20] {
        let before = log.stats();
        for _ in 0..10 {
            let t = log.open("kv/a").await.unwrap().tenant;
            for _ in 0..commits {
                t.durable(t.append(&[&[7; 200]]).unwrap()).await.unwrap();
            }
            t.close().await.unwrap();
        }
        println!("wake, {commits} commits one after the other, sleep, on an idle node: ${:.2} a million wakes", dollars(before, log.stats()) / 10.0 * 1e6);
    }
    let ids: Vec<String> = (0..500).map(|i| format!("kv/crashed-{i}")).collect();
    for id in &ids {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let open = futures::future::join_all(ids.iter().map(|id| log.open(id))).await;
    for _ in 0..4 {
        for t in &open {
            t.as_ref().unwrap().tenant.append(&[b"x"]).unwrap();
        }
        log.flush().await.unwrap();
    }
    let next = Log::start("m", b.objects(), LogConfig::default()).await.unwrap();
    let began = Instant::now();
    for o in futures::future::join_all(ids.iter().map(|id| next.open(id))).await {
        assert_eq!(frames(&mut o.unwrap()).await.len(), 4);
    }
    let s = next.stats();
    println!("500 databases taken from a node: {} ms, {} PUTs, {} GETs, {} LISTs", began.elapsed().as_millis(), s.puts, s.gets, s.lists);
}
