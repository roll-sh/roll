//! Review rv-log: what is wrong with the log, one test for each finding. They fail until it's fixed.

mod common;

use common::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::*;

const HOUR: Duration = Duration::from_secs(3600);

struct Peak;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static MOST: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let now = LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize;
        MOST.fetch_max(now, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Peak = Peak;

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// `Log::look` accepts a manifest that changed when it names the same owner's log again. But the owner
/// left the log in between, and the log's index was written without what it had there.
#[tokio::test]
async fn a_branch_has_what_was_acknowledged_when_its_parent_left_the_log_and_came_back() {
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let one = Log::start("n1", b.objects(), quick()).await.unwrap();
    let two = Log::start("n2", slow.objects(), quick()).await.unwrap();
    for id in ["kv/a", "kv/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (one.open("kv/a").await.unwrap().tenant, one.open("kv/other").await.unwrap().tenant);
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await;
    }
    // All four are acknowledged. The branch has read the manifest and is about to look into the log.
    slow.hold(Some("dblog/idx"));
    let branch = tokio::spawn(async move { two.branch("kv/a", "kv/b", At::Now, HOUR).await.map(|()| two) });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // A state, a commit: the manifest names no log, and then the same log with the same epoch.
    t.advance(state(2, &[])).await.unwrap();
    say(&t, "e").await;
    for i in 0..300 {
        say(&other, &i.to_string()).await;
    }
    while b.objects().list("dblog/idx/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    slow.hold(None);
    let two = branch.await.unwrap().unwrap();
    let mut o = two.open("kv/b").await.unwrap();
    let end = o.state.covered + frames(&mut o).await.len() as u64;
    assert!(end >= 4, "frame 4 was acknowledged before the branch was asked for; it ends at {end}");
}

/// Garbage collection takes the fence away after the quarantine. A former owner that was quiet since
/// then finds its next number free, and acknowledges.
#[tokio::test]
async fn a_former_owner_that_was_quiet_for_longer_than_the_quarantine_acknowledges_nothing() {
    let b = Bucket::new(2, Faults::default());
    let cfg = LogConfig { quarantine: Duration::from_millis(400), ..quick() };
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", b.objects(), cfg).await.unwrap();
    one.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let old = one.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&old, s).await;
    }
    let new = two.open("kv/a").await.unwrap().tenant;
    say(&new, "e").await;
    new.close().await.unwrap();
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        two.collect_garbage().await.unwrap();
    }
    let told = old.durable(old.append(&[b"lost"]).unwrap()).await;
    let has = texts(&mut two.open("kv/a").await.unwrap()).await;
    assert!(told.is_err() || has.iter().any(|f| f == "lost"), "acknowledged by a former owner, and not there: {has:?}");
}

/// A node that commits without a break makes 20 segments a second, and each is there for a day at least.
const A_DAY: u64 = 20 * 86_400;

fn index(entries: impl Iterator<Item = (u64, serde_json::Value)>) -> bytes::Bytes {
    zstd::encode_all(&serde_json::to_vec(&serde_json::json!({ "entries": entries.collect::<Vec<_>>() })).unwrap()[..], 1).unwrap().into()
}

/// The book names each segment twice, and what is read may unpack to 256 MiB.
#[tokio::test]
async fn garbage_is_still_collected_after_a_busy_day_of_one_node() {
    let objects = Bucket::new(3, Faults::default()).objects();
    let log = Log::start("gc", objects.clone(), LogConfig::default()).await.unwrap();
    // A task's id, as the fleet's nodes have. The segments' own bytes are never looked at once an index has them.
    let dir = format!("node-0123456789abcdef.{:016x}", 7);
    // (A day, and the six hours until the pass that finds it over.)
    let last = (A_DAY * 5 / 4).next_multiple_of(256);
    for seq in 1..=last {
        objects.put(&format!("dblog/seg/{dir}/{seq:016}.zst"), bytes::Bytes::new()).await.unwrap();
    }
    // Every block has its index, as in a log that is whole.
    for end in (256..=last).step_by(256) {
        objects.put(&format!("dblog/idx/{dir}/{end:016}.zst"), index(std::iter::empty())).await.unwrap();
    }
    log.collect_garbage().await.unwrap();
    let book = zstd::decode_all(&objects.get("dblog/gc/book.zst").await.unwrap().unwrap()[..]).unwrap().len();
    println!("{last} segments: a book of {} MiB, {} bytes a segment", book >> 20, book as u64 / last);
    log.collect_garbage().await.expect("the next pass, and every one after it");
}

/// What a pass holds in memory doesn't grow with the log: a day of a busy node is 6,750 indexes.
#[tokio::test]
async fn a_pass_holds_little_of_the_log_in_memory() {
    let mut most = Vec::new();
    for blocks in [15u64, 60] {
        let objects = Bucket::new(4, Faults::default()).objects();
        let log = Log::start("gc", objects.clone(), LogConfig::default()).await.unwrap();
        let dir = format!("node-0123456789abcdef.{:016x}", 7);
        // 100 databases that commit as fast as they can are in every segment.
        for block in 0..blocks {
            let entries = (1..=256u64).flat_map(|s| (0..100u64).map(move |t| (block * 256 + s, serde_json::json!({ "t": format!("sqlite/sqdb-{t:012}"), "e": 1_800_000_000_000u64, "f": s, "l": s, "ms": 1_800_000_000_000u64, "o": 900, "z": 9000, "r": 20000, "s": t * 200, "n": 200 }))));
            objects.put(&format!("dblog/idx/{dir}/{:016}.zst", (block + 1) * 256), index(entries)).await.unwrap();
        }
        let before = LIVE.load(Relaxed);
        MOST.store(before, Relaxed);
        log.collect_garbage().await.unwrap();
        most.push((MOST.load(Relaxed) - before) >> 20);
    }
    println!("MiB at most for 15 and 60 indexes: {most:?}");
    assert!(most[1] <= most[0] * 2, "{most:?} MiB: it grows with the log");
}

/// `Fenced` from `durable` doesn't say that the commit isn't there: its answer was lost, and the next
/// owner has it. sqlite-worker tells the client "try again in a moment", who then does it twice.
#[tokio::test]
async fn a_commit_that_the_next_owner_has_is_not_told_as_refused() {
    let b = Bucket::new(6, Faults::default());
    let one = Log::start("n1", b.objects(), quick()).await.unwrap();
    let two = Log::start("n2", b.objects(), quick()).await.unwrap();
    one.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let t = one.open("kv/a").await.unwrap().tenant;
    b.faults.lock().unanswered = 1.0;
    let lsn = t.append(&[b"once"]).unwrap();
    // Its tries are far apart by now.
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.faults.lock().unanswered = 0.0;
    let mut o = two.open("kv/a").await.unwrap();
    let has = texts(&mut o).await;
    say(&o.tenant, "next").await;
    let told = t.durable(lsn).await;
    assert!(told.is_ok() || has.is_empty(), "stored ({has:?}), and told as {told:?}");
}

/// As cost.rs's test of a load, but the small one asks `ready` before it appends, as sqlite-store does.
#[tokio::test(start_paused = true)]
async fn a_load_does_not_hold_up_those_who_ask_for_room() {
    let b = Bucket::new(3, Faults { latency: Duration::from_millis(25), jitter: Duration::from_millis(10), speed: 1_600_000, ..Default::default() });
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
            let began = tokio::time::Instant::now();
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                small.ready().await.unwrap();
                small.durable(small.append(&[b"a small commit"]).unwrap()).await.unwrap();
            })
            .await;
            worst = worst.max(began.elapsed());
        }
        worst
    };
    tokio::select! {
        _ = loading => unreachable!(),
        worst = committing => assert!(worst < Duration::from_millis(300), "{worst:?}"),
    }
}

/// sqlite-control asks `stored_bytes` at every close, also of a database that was only read.
#[tokio::test]
async fn letting_go_of_a_branch_does_not_ask_for_all_its_siblings() {
    let b = Bucket::new(7, Faults::default());
    let log = Log::start("n", b.objects(), quick()).await.unwrap();
    log.create("kv/a", state(0, &[]), HOUR).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "a").await;
    let key = t.new_key("layer");
    log.objects().put(&key, bytes("x")).await.unwrap();
    t.advance(state(1, &[&key])).await.unwrap();
    for i in 0..100 {
        log.branch("kv/a", &format!("kv/b{i}"), At::Now, HOUR).await.unwrap();
    }
    let before = log.stats();
    log.open("kv/b0").await.unwrap().tenant.close().await.unwrap();
    let read = log.stats();
    log.stored_bytes("kv/b0").await.unwrap();
    let asked = log.stats();
    let of = |a: Stats, b: Stats| (b.gets - a.gets, b.puts - a.puts, b.lists - a.lists);
    println!("a wake that reads: {:?} (GET, PUT, LIST); stored_bytes after it: {:?}", of(before, read), of(read, asked));
    assert!(asked.lists - read.lists <= 1, "{} lists", asked.lists - read.lists);
}
