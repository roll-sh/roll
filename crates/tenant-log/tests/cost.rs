//! The budget of docs/databases/README.md: requests go by the node, a sleeping tenant is nothing.
//! Time is virtual where it says so, on S3 as the benchmarks model it: 25 ms ± 10 a request.

mod common;

use common::*;
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::*;
use tokio::time::Instant;

const S3: Faults = Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(10), refused: 0.0, unanswered: 0.0, slow: 0.0, speed: 0 };

struct Live;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Live {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Live = Live;

async fn node(b: &Arc<Bucket>) -> Arc<Log> {
    Log::start("n", b.objects(), LogConfig::default()).await.unwrap()
}

/// `n` databases that each commit again as soon as they can for a second. Uploads, and commits.
async fn a_second_of(n: usize) -> (u64, usize) {
    let log = node(&Bucket::new(1, S3)).await;
    let mut open = Vec::new();
    for i in 0..n {
        log.create(&format!("kv/{i}"), state(0, &[]), Duration::ZERO).await.unwrap();
        open.push(log.open(&format!("kv/{i}")).await.unwrap().tenant);
    }
    // The first commits of a wake go into the manifest, each by itself.
    futures::future::join_all(open.iter().map(|t| async move {
        for _ in 0..3 {
            t.durable(t.append(&[b"a small commit"]).unwrap()).await.unwrap();
        }
    }))
    .await;
    let (before, end) = (log.stats().puts, Instant::now() + Duration::from_secs(1));
    let commits = futures::future::join_all(open.iter().map(|t| async move {
        let mut n = 0;
        while Instant::now() < end {
            t.durable(t.append(&[b"a small commit"]).unwrap()).await.unwrap();
            n += 1;
        }
        n
    }))
    .await;
    (log.stats().puts - before, commits.iter().sum())
}

#[tokio::test(start_paused = true)]
async fn a_hundred_busy_databases_upload_no_more_than_one() {
    let ((one, _), (hundred, commits)) = (a_second_of(1).await, a_second_of(100).await);
    assert!(hundred <= one + 1, "{hundred} uploads for a hundred, {one} for one");
    assert!(commits > 1000, "{commits}");
}

#[tokio::test(start_paused = true)]
async fn an_idle_node_asks_nothing_and_a_wake_costs_what_it_stores() {
    let b = Bucket::new(2, Faults { jitter: Duration::ZERO, ..S3 });
    let log = node(&b).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    // A first commit waits for its own upload only.
    let (began, puts) = (Instant::now(), log.stats().puts);
    t.durable(t.append(&[b"x"]).unwrap()).await.unwrap();
    assert!(began.elapsed() < Duration::from_millis(30), "{:?}", began.elapsed());
    assert_eq!(log.stats().puts - puts, 1);
    let before = log.stats();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(log.stats(), before);
    assert_eq!(tokio::runtime::Handle::current().metrics().num_alive_tasks(), 0);
    t.close().await.unwrap();
    // It had nothing to say.
    assert_eq!(log.stats(), before);
    let began = Instant::now();
    let mut o = log.open("kv/a").await.unwrap();
    let opened = began.elapsed();
    assert_eq!(frames(&mut o).await.len(), 1);
    // What it hadn't stored in objects of its own came with the manifest.
    assert_eq!(began.elapsed(), opened);
    assert!(opened < Duration::from_millis(30), "{opened:?}");
    o.tenant.close().await.unwrap();
    let now = log.stats();
    assert_eq!((now.gets - before.gets, now.puts - before.puts, now.lists - before.lists), (1, 0, 0));
}

#[tokio::test]
async fn collecting_garbage_reads_nothing_of_those_that_sleep() {
    let b = Bucket::new(4, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    for i in 0..200 {
        let id = format!("kv/{i}");
        log.create(&id, state(0, &[]), Duration::ZERO).await.unwrap();
        let t = log.open(&id).await.unwrap().tenant;
        // More than one commit's worth, for some of it to have been in the log.
        for n in 0..1 + i % 5 {
            t.durable(t.append(&[&[n as u8]]).unwrap()).await.unwrap();
        }
        t.close().await.unwrap();
    }
    for _ in 0..3 {
        log.collect_garbage().await.unwrap();
    }
    assert_eq!(log.objects().list("dblog/seg/").await.unwrap(), []);
    let before = log.stats();
    assert_eq!(log.collect_garbage().await.unwrap(), 0);
    let now = log.stats();
    assert_eq!((now.gets - before.gets, now.puts - before.puts, now.lists - before.lists), (1, 0, 2));
}

/// Commits by one client that waits for each, as long as they take: how many, and the slowest.
async fn one_by_one(t: &Tenant, time: Duration) -> (u32, Duration) {
    let (began, mut n, mut worst) = (Instant::now(), 0, Duration::ZERO);
    while began.elapsed() < time {
        let start = Instant::now();
        t.durable(t.append(&[b"a small commit"]).unwrap()).await.unwrap();
        (n, worst) = (n + 1, worst.max(start.elapsed()));
    }
    (n, worst)
}

#[tokio::test(start_paused = true)]
async fn who_writes_alone_goes_at_the_speed_of_storage_until_its_share_is_spent() {
    let log = node(&Bucket::new(5, S3)).await;
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, b) = (log.open("kv/a").await.unwrap().tenant, log.open("kv/b").await.unwrap().tenant);
    let (began, before) = (Instant::now(), log.stats().puts);
    let (n, worst) = one_by_one(&a, Duration::from_secs(5)).await;
    assert!(n > 170 && worst < Duration::from_millis(40), "{n} commits, the slowest {worst:?}");
    // For hours, though, a node uploads as often as the gap allows: this is ten minutes of it.
    one_by_one(&a, Duration::from_secs(600)).await;
    let (n, _) = one_by_one(&a, Duration::from_secs(10)).await;
    assert!((190..=205).contains(&n), "{n}");
    // And it hasn't spent what others have.
    let (n, worst) = one_by_one(&b, Duration::from_secs(60)).await;
    assert!(n > 2000 && worst < Duration::from_millis(40), "{n} commits, the slowest {worst:?}");
    let (puts, most) = (log.stats().puts - before, 5000 + began.elapsed().as_millis() as u64 / 50 + 6);
    assert!(puts <= most, "{puts} uploads, {most} at most");
}

#[tokio::test(start_paused = true)]
async fn a_database_that_loads_much_does_not_hold_the_others_up() {
    // Sizes are a 50th of the real ones: 80 MB/s a request, segments of 4 MB, 64 MB may wait.
    let b = Bucket::new(3, Faults { speed: 1_600_000, ..S3 });
    let log = Log::start("n", b.objects(), LogConfig { flush_bytes: 80 << 10, max_pending_bytes: 1280 << 10, ..Default::default() }).await.unwrap();
    for id in ["kv/load", "kv/small"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (load, small) = (log.open("kv/load").await.unwrap().tenant, log.open("kv/small").await.unwrap().tenant);
    let loading = async {
        loop {
            load.ready().await.unwrap();
            load.append(&[&std::array::from_fn::<u8, 4096, _>(|_| rand::random())]).unwrap();
        }
    };
    let committing = async {
        let mut worst = Duration::ZERO;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let began = Instant::now();
            let lsn = small.append(&[b"a small commit"]).unwrap();
            tokio::time::timeout(Duration::from_secs(1), small.durable(lsn)).await.expect("held up by the load").unwrap();
            worst = worst.max(began.elapsed());
        }
        worst
    };
    tokio::select! {
        _ = loading => unreachable!(),
        worst = committing => assert!(worst < Duration::from_millis(300), "{worst:?}"),
    }
}

/// Real files, for what is stored not to count as memory.
#[tokio::test]
async fn databases_used_once_leave_nothing_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::start("n", Objects::new(&StorageConfig::Local(dir.path().into())).unwrap(), quick()).await.unwrap();
    let use_once = |i: usize| {
        let log = &log;
        async move {
            let id = format!("kv/{i:036}");
            log.create(&id, state(0, &[]), Duration::from_secs(86_400)).await.unwrap();
            let t = log.open(&id).await.unwrap().tenant;
            // Some of them name the node's log, and most of those never write there.
            for _ in 0..1 + i % 4 {
                t.durable(t.append(&[b"hello"]).unwrap()).await.unwrap();
            }
            t.close().await.unwrap();
        }
    };
    futures::StreamExt::for_each_concurrent(futures::stream::iter(0..200), 64, use_once).await;
    let before = LIVE.load(Relaxed);
    futures::StreamExt::for_each_concurrent(futures::stream::iter(200..2200), 64, use_once).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let grown = LIVE.load(Relaxed) - before;
    println!("2,000 databases used once: {grown} bytes");
    assert!(grown < 64 << 10, "{grown} bytes for databases nobody uses");
}
