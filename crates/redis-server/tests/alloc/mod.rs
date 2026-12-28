//! For measuring only: small SETs and GETs, pipelined, against roll's redis in this process, from threads that allocate nothing.
use redis_engine::Config;
use redis_server::Database;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const PIPELINE: usize = 64;

pub fn run(name: &str) {
    let secs: f64 = std::env::var("BENCH_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(3.0);
    // What a call costs by itself.
    let n = 40_000_000u64;
    let began = Instant::now();
    for i in 0..n { drop(std::hint::black_box(Vec::<u8>::with_capacity(16 + (i & 63) as usize))); }
    let ns = began.elapsed().as_nanos() as f64 / n as f64;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).on_thread_park(redis_server::idle_collect).enable_all().build().unwrap();
    let addr = rt.block_on(async { let db = Database::new("bench", Config::default(), 1); db.start_cron(); redis_server::start_single(db, None).await.unwrap() });
    let mut out = Vec::new();
    for set in [true, false] {
        let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let clients: Vec<_> = (0..4u64).map(|c| {
            let (stop, done) = (stop.clone(), done.clone());
            std::thread::spawn(move || {
                let mut s = std::net::TcpStream::connect(addr).unwrap();
                s.set_nodelay(true).unwrap();
                let batches: Vec<Vec<u8>> = (0..64u64).map(|b| {
                    let mut v = Vec::new();
                    for i in 0..PIPELINE as u64 {
                        let k = format!("key:{:06}", (c * 7919 + b * 104_729 + i * 1_299_709) % 100_000);
                        if set { write!(v, "*3\r\n$3\r\nSET\r\n${}\r\n{k}\r\n$16\r\n{:016}\r\n", k.len(), i).unwrap() } else { write!(v, "*2\r\n$3\r\nGET\r\n${}\r\n{k}\r\n", k.len()).unwrap() }
                    }
                    v
                }).collect();
                let mut buf = vec![0u8; 64 << 10];
                let mut b = 0;
                while !stop.load(Relaxed) {
                    s.write_all(&batches[b % 64]).unwrap();
                    b += 1;
                    // `+OK\r\n` is a line, and `$16\r\n…\r\n` two: every key was set before.
                    let mut left = PIPELINE * if set { 1 } else { 2 };
                    while left > 0 {
                        let n = s.read(&mut buf).unwrap();
                        assert!(n > 0);
                        left -= buf[..n].iter().filter(|b| **b == b'\n').count();
                    }
                    done.fetch_add(PIPELINE as u64, Relaxed);
                }
            })
        }).collect();
        std::thread::sleep(Duration::from_millis(500));
        let (from, began) = (done.load(Relaxed), Instant::now());
        std::thread::sleep(Duration::from_secs_f64(secs));
        out.push((done.load(Relaxed) - from) as f64 / began.elapsed().as_secs_f64());
        stop.store(true, Relaxed);
        clients.into_iter().for_each(|c| c.join().unwrap());
    }
    println!("RUN {name} set {:.0}", out[0]);
    println!("RUN {name} get {:.0}", out[1]);
    println!("RUN {name} call_per_s {:.0}", 1e9 / ns);
}
