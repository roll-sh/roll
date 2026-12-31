//! The budget of docs/databases/README.md: requests go by the node, a sleeping tenant is nothing.
//! Time is virtual where it says so, on S3 as the benchmarks model it: 25 ms ± 10 a request.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;
use tokio::time::Instant;

const S3: Faults = Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(10), refused: 0.0, unanswered: 0.0, slow: 0.0, speed: 0, clock: None };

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
    // One that takes over from a node that may still have it: the write that refuses that one.
    log.open_claiming("kv/a", true, |_| {}).await.unwrap().tenant.close().await.unwrap();
    let then = log.stats();
    assert_eq!((then.gets - now.gets, then.puts - now.puts, then.lists - now.lists), (1, 1, 0));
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
    assert_eq!(log.collect_garbage().await.unwrap().gone, 0);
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
    // For hours, though, a node uploads as often as the gap allows: this is a minute of it.
    one_by_one(&a, Duration::from_secs(55)).await;
    let (n, _) = one_by_one(&a, Duration::from_secs(10)).await;
    assert!((190..=205).contains(&n), "{n}");
    // And it hasn't spent what others have.
    let (n, worst) = one_by_one(&b, Duration::from_secs(5)).await;
    assert!(n > 170 && worst < Duration::from_millis(40), "{n} commits, the slowest {worst:?}");
    let (puts, most) = (log.stats().puts - before, 500 + began.elapsed().as_millis() as u64 / 50 + 6);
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

/// The frames of one that commits little are in many segments, a request each to read back: a flush or a close would keep its clients
/// waiting for them. So they stay in memory, however much another one writes.
#[tokio::test(start_paused = true)]
async fn who_commits_little_reads_nothing_back() {
    let log = node(&Bucket::new(4, S3)).await;
    let day = Duration::from_secs(86_400);
    for id in ["kv/much", "kv/little"] {
        log.create(id, state(0, &[]), day).await.unwrap();
    }
    let (much, little) = (log.open("kv/much").await.unwrap().tenant, log.open("kv/little").await.unwrap().tenant);
    // More than all that stays in memory, and what of that a large one would leave free.
    for bytes in std::iter::repeat_n(1 << 20, 80).chain(std::iter::repeat_n(66 << 10, 20)) {
        much.durable(much.append(&[&vec![7; bytes]]).unwrap()).await.unwrap();
    }
    let commits = async || {
        let mut last = 0;
        for _ in 0..300 {
            last = little.append(&[&[1; 400]]).unwrap();
            little.durable(last).await.unwrap();
        }
        last
    };
    let last = commits().await;
    assert!(little.backlog().1 > 250, "{:?}", little.backlog());
    let gets = log.stats().gets;
    little.advance(state(last, &[])).await.unwrap();
    assert_eq!(log.stats().gets - gets, 0, "a flush read frames back");
    commits().await;
    little.close().await.unwrap();
    assert_eq!(log.stats().gets - gets, 0, "a close read frames back");
}
