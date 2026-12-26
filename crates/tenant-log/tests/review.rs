//! Review rv-log: what is wrong with the log, one test for each finding. They fail until it's fixed.

mod common;

use common::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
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
    objects.put(&format!("dblog/idx/{dir}/{last:016}.zst"), index(std::iter::empty())).await.unwrap();
    log.collect_garbage().await.unwrap();
    let book = zstd::decode_all(&objects.get("dblog/gc/book.zst").await.unwrap().unwrap()[..]).unwrap().len();
    println!("{last} segments: a book of {} MiB, {} bytes a segment", book >> 20, book as u64 / last);
    log.collect_garbage().await.expect("the next pass, and every one after it");
}

/// What a pass holds in memory for the entries of a day's indexes.
#[tokio::test]
async fn a_pass_holds_little_of_the_log_in_memory() {
    let objects = Bucket::new(4, Faults::default()).objects();
    let log = Log::start("gc", objects.clone(), LogConfig::default()).await.unwrap();
    let dir = format!("node-0123456789abcdef.{:016x}", 7);
    // 100 databases that commit as fast as they can are in every segment.
    let (tenants, blocks) = (100u64, 40u64);
    for block in 0..blocks {
        let entries = (1..=256u64).flat_map(|s| (0..tenants).map(move |t| (block * 256 + s, serde_json::json!({ "t": format!("sqlite/sqdb-{t:012}"), "e": 1_800_000_000_000u64, "f": s, "l": s, "ms": 1_800_000_000_000u64, "o": 900, "z": 9000, "r": 20000, "s": t * 200, "n": 200 }))));
        objects.put(&format!("dblog/idx/{dir}/{:016}.zst", (block + 1) * 256), index(entries)).await.unwrap();
    }
    let before = LIVE.load(Relaxed);
    MOST.store(before, Relaxed);
    log.collect_garbage().await.unwrap();
    let held = (MOST.load(Relaxed) - before) as u64;
    let day = held / blocks * (A_DAY / 256);
    println!("{} entries: {} MiB at most; a day of one such node: {} GiB", tenants * blocks * 256, held >> 20, day >> 30);
    assert!(day < 1 << 30, "{} GiB for a day of one node", day >> 30);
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
