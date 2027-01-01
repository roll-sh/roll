//! What is kept, for whom, and what goes. The quarantine is zero where nothing else is going on. Where it
//! matters it's long, and goes by when a test says so ([`later`]), not when the machine finds the time.

mod common;

use common::*;
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

thread_local! {
    /// How far the wall clock of this test is ahead (ms). Each has a thread of its own.
    static AHEAD: Cell<i64> = const { Cell::new(0) };
}

fn later(by: Duration) {
    AHEAD.set(AHEAD.get() + by.as_millis() as i64);
}

async fn start(name: &str, objects: pg_storage::Objects, cfg: LogConfig) -> Arc<Log> {
    Tuning { clock: || (Tuning::DEFAULT.clock)() + AHEAD.get(), ..Tuning::DEFAULT }.set();
    Log::start(name, objects, cfg).await.unwrap()
}

async fn node(name: &str, b: &Arc<Bucket>, quarantine: Duration) -> Arc<Log> {
    start(name, b.objects(), LogConfig { quarantine, ..quick() }).await
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

async fn layer(log: &Log, t: &Tenant, covered: Lsn) -> String {
    let key = t.new_key("layer");
    log.objects().put(&key, bytes(&"x".repeat(1000))).await.unwrap();
    t.advance(state(covered, &[&key])).await.unwrap();
    key
}

async fn count(log: &Log, prefix: &str) -> usize {
    log.objects().list(prefix).await.unwrap().len()
}

#[tokio::test]
async fn a_tenant_with_a_long_history_keeps_none_of_the_shared_segments() {
    let b = Bucket::new(1, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    let (mut open, ids) = (Vec::new(), ["kv/long", "kv/none"]);
    for (id, retention) in ids.into_iter().zip([LONG, Duration::ZERO]) {
        log.create(id, state(0, &[]), retention).await.unwrap();
        open.push(log.open(id).await.unwrap().tenant);
    }
    for i in 1..=20u64 {
        say(&open[0], &format!("long {i}")).await;
        say(&open[1], &format!("none {i}")).await;
    }
    assert_eq!(log.collect_garbage().await.unwrap().gone, 0);
    for t in &open {
        layer(&log, t, 20).await;
    }
    log.collect_garbage().await.unwrap();
    assert_eq!(count(&log, "dblog/seg/").await, 0);
    // The one's history is whole all the same, the other's is gone.
    log.branch("kv/long", "kv/b", At::Lsn(7), LONG).await.unwrap();
    assert_eq!(texts(&mut log.open("kv/b").await.unwrap()).await.last().unwrap(), "long 7");
    assert!(matches!(log.branch("kv/none", "kv/c", At::Lsn(7), LONG).await, Err(Error::OutOfHistory(_))));
}

#[tokio::test]
async fn an_open_tenant_keeps_the_segments_its_frames_are_in_and_no_others() {
    let b = Bucket::new(2, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    for id in ["kv/quiet", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (quiet, busy) = (log.open("kv/quiet").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant);
    for s in ["a", "b", "c", "one"] {
        say(&quiet, s).await;
    }
    let mut last = 0;
    for i in 0..600 {
        last = say(&busy, &format!("{i}")).await;
    }
    layer(&log, &busy, last).await;
    log.collect_garbage().await.unwrap();
    // The one of "one", and those no index describes yet.
    let left = count(&log, "dblog/seg/").await;
    assert!(left > 1 && left <= 1 + 256, "{left}");
    drop(quiet);
    let next = node("m", &b, Duration::ZERO).await;
    assert_eq!(texts(&mut next.open("kv/quiet").await.unwrap()).await, ["a", "b", "c", "one"]);
}

#[tokio::test]
async fn a_branch_outlives_its_parent_and_pays_for_what_only_it_needs() {
    let b = Bucket::new(3, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    let shared = layer(&log, &t, 1).await;
    log.branch("kv/a", "kv/b", At::Now, LONG).await.unwrap();
    log.branch("kv/b", "kv/c", At::Now, LONG).await.unwrap();
    for id in ["kv/a", "kv/b", "kv/c"] {
        let (own, all) = log.stored_bytes(id).await.unwrap();
        // It is whose it was made for, and costs a branch nothing.
        assert!((own > 1000) == (id == "kv/a") && all > 1000, "{id}: {own} of {all}");
    }
    // The parent goes on without it: two still share it.
    say(&t, "two").await;
    let own = layer(&log, &t, 2).await;
    log.collect_garbage().await.unwrap();
    assert!(log.objects().exists(&shared).await.unwrap());
    log.delete("kv/a").await.unwrap();
    t.fenced().await;
    log.delete("kv/b").await.unwrap();
    log.collect_garbage().await.unwrap();
    assert!(!log.objects().exists(&own).await.unwrap());
    assert!(matches!(log.open("kv/a").await, Err(Error::NotFound(_))));
    let (own, all) = log.stored_bytes("kv/c").await.unwrap();
    assert!(own < 1000 && all > 1000, "{own} of {all}");
    assert!(log.objects().exists(&shared).await.unwrap());
    log.delete("kv/c").await.unwrap();
    // From the last branch up to where it all came from.
    for _ in 0..6 {
        log.collect_garbage().await.unwrap();
    }
    assert_eq!(log.objects().list("dblog/t/").await.unwrap(), []);
    // Its name is free again.
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
}

#[tokio::test]
async fn what_is_dropped_or_not_named_yet_stays_for_the_quarantine() {
    let b = Bucket::new(4, Faults::default());
    let log = node("n", &b, Duration::from_secs(400)).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let early = t.new_key("layer");
    log.objects().put(&early, bytes("x")).await.unwrap();
    assert_eq!(log.collect_garbage().await.unwrap().gone, 0);
    // (Less than half of it: `new_key`.)
    later(Duration::from_secs(150));
    say(&t, "one").await;
    t.advance(state(1, &[&early])).await.unwrap();
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    // Longer ago than the quarantine a pass saw that nobody needed it. But since then somebody did.
    later(Duration::from_secs(300));
    log.collect_garbage().await.unwrap();
    assert!(log.objects().exists(&early).await.unwrap());
    for _ in 0..2 {
        later(Duration::from_secs(450));
        log.collect_garbage().await.unwrap();
    }
    assert!(!log.objects().exists(&early).await.unwrap());
}

#[tokio::test]
async fn a_sleeping_tenants_history_goes_when_its_time_is_over() {
    let b = Bucket::new(5, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), Duration::from_millis(300)).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    let old = layer(&log, &t, 1).await;
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    t.close().await.unwrap();
    log.collect_garbage().await.unwrap();
    let before = log.oldest_ms("kv/a").await.unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    for _ in 0..3 {
        log.collect_garbage().await.unwrap();
    }
    assert!(log.oldest_ms("kv/a").await.unwrap() >= before);
    assert!(matches!(log.branch("kv/a", "kv/b", At::Lsn(1), LONG).await, Err(Error::OutOfHistory(_))));
    assert!(!log.objects().exists(&old).await.unwrap());
}

#[tokio::test]
async fn an_object_nobody_ever_named_goes_with_its_handle() {
    let b = Bucket::new(6, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let (used, left) = (t.new_key("layer"), t.new_key("layer"));
    for k in [&used, &left] {
        log.objects().put(k, bytes("x")).await.unwrap();
    }
    say(&t, "a").await;
    t.advance(state(1, &[&used])).await.unwrap();
    t.close().await.unwrap();
    log.flush().await.unwrap();
    log.collect_garbage().await.unwrap();
    assert!(log.objects().exists(&used).await.unwrap() && !log.objects().exists(&left).await.unwrap());
}

/// Garbage collection learns from the log whose manifest names it. If the segment that says so meets
/// a fence, and its tenant is gone by then, the next one still has to say it.
#[tokio::test]
async fn a_log_is_kept_for_a_tenant_whose_owner_died_before_its_first_frame_there() {
    let b = Bucket::new(7, Faults::default());
    let first = b.another();
    let (one, two) = (start("n1", first.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await, node("n2", &b, Duration::ZERO).await);
    let mut open = Vec::new();
    for id in ["kv/taken", "kv/busy", "kv/left"] {
        one.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
        open.push(one.open(id).await.unwrap().tenant);
    }
    let (left, busy, taken) = (open.pop().unwrap(), open.pop().unwrap(), open.pop().unwrap());
    for t in [&taken, &busy, &left] {
        for s in ["a", "b", "c"] {
            // The third commit names the log, and no frame of the last one ever goes there.
            say(t, s).await;
        }
    }
    first.hold(Some("dblog/seg"));
    taken.append(&[b"lost"]).unwrap();
    let mut last = busy.append(&[b"d"]).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(left);
    two.open("kv/taken").await.unwrap().tenant.close().await.unwrap();
    first.hold(None);
    for i in 0..300 {
        busy.durable(last).await.unwrap();
        last = busy.append(&[format!("{i}").as_bytes()]).unwrap();
    }
    busy.durable(last).await.unwrap();
    layer(&one, &busy, last).await;
    for _ in 0..3 {
        two.collect_garbage().await.unwrap();
    }
    // Without it, the next owner would take a number in the middle of the log for its end, and put
    // its fence where the old one never looks.
    assert_eq!(count(&two, "dblog/idx/").await, 1);
    let mut o = two.open("kv/left").await.unwrap();
    assert_eq!(texts(&mut o).await, ["a", "b", "c"]);
    o.tenant.close().await.unwrap();
    for _ in 0..3 {
        two.collect_garbage().await.unwrap();
    }
    assert_eq!(count(&two, "dblog/idx/").await, 0);
}

#[tokio::test]
async fn a_deletion_is_noticed_by_a_pass_that_ran_while_it_was_under_way() {
    let b = Bucket::new(9, Faults::default());
    let first = b.another();
    let quarantine = Duration::from_secs(1000);
    let one = start("n1", first.objects(), LogConfig { quarantine, ..quick() }).await;
    let two = node("n2", &b, quarantine).await;
    one.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    // It is noted, and not done yet.
    first.hold(Some("kv/a/manifest"));
    let deleting = tokio::spawn(async move { one.delete("kv/a").await.map(|()| one) });
    while count(&two, "dblog/seg/").await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    two.collect_garbage().await.unwrap();
    first.hold(None);
    let _one = deleting.await.unwrap().unwrap();
    for _ in 0..12 {
        later(quarantine / 4);
        two.collect_garbage().await.unwrap();
    }
    assert_eq!(two.objects().list("dblog/").await.unwrap().iter().filter(|(k, _)| !k.contains("/gc/")).count(), 0);
}

#[tokio::test]
async fn parents_and_branches_deleted_together_leave_nothing_even_if_passes_die() {
    let b = Bucket::new(8, Faults::default());
    let dying = b.another();
    let other = start("m", dying.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await;
    dying.hold(Some("dblog/gc"));
    let log = node("n", &b, Duration::ZERO).await;
    // Whichever a pass comes to first.
    for (parent, child) in [("kv/a", "kv/b"), ("kv/z", "kv/y")] {
        log.create(parent, state(0, &[]), LONG).await.unwrap();
        let t = log.open(parent).await.unwrap().tenant;
        say(&t, "one").await;
        layer(&log, &t, 1).await;
        t.close().await.unwrap();
        log.branch(parent, child, At::Now, LONG).await.unwrap();
        log.delete(parent).await.unwrap();
        log.delete(child).await.unwrap();
    }
    for _ in 0..8 {
        // One that never gets to write down what it did.
        let _ = tokio::time::timeout(Duration::from_millis(30), other.collect_garbage()).await;
        log.collect_garbage().await.unwrap();
    }
    assert_eq!(log.objects().list("dblog/t/").await.unwrap(), []);
}

/// Its manifest names the log from a late segment on, and has a frame in an early one. The index of
/// the early ones alone says whose that is.
async fn an_early_segment(quarantine: Duration) {
    let b = Bucket::new(10, Faults::default());
    let cfg = LogConfig { quarantine, ..quick() };
    let log = start("n", b.objects(), cfg).await;
    for id in ["kv/a", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy) = (log.open("kv/a").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant);
    for s in ["a", "b", "c", "d"] {
        futures::join!(say(&a, s), say(&busy, s));
    }
    // The log goes on past the index of "d"'s segment before `a` stores a state. (Without this the
    // manifest names the log from the same block on, and that index stays.)
    for i in 0..300 {
        say(&busy, &format!("before {i}")).await;
    }
    // A frame on its way while the state is stored: the tenant stays in the log.
    let last = a.append(&[b"e"]).unwrap();
    a.advance(state(1, &[])).await.unwrap();
    let manifest = String::from_utf8(log.objects().get("dblog/t/kv/a/manifest.json").await.unwrap().unwrap().to_vec()).unwrap();
    assert!(manifest.contains("\"segment\""), "it is to have a frame in a segment: {manifest}");
    a.durable(last).await.unwrap();
    for i in 0..600 {
        say(&busy, &i.to_string()).await;
    }
    let end = say(&busy, "end").await;
    busy.advance(state(end, &[])).await.unwrap();
    for _ in 0..5 {
        later(quarantine * 11 / 10);
        log.collect_garbage().await.unwrap();
    }
    // Everything of `a` was acknowledged, and it is still open.
    drop(a);
    let next = start("m", b.objects(), LogConfig { quarantine, ..quick() }).await;
    let mut o = next.open("kv/a").await.expect("opened");
    let mut has = Vec::new();
    while let Some(f) = futures::StreamExt::next(&mut o.replay).await {
        has.push(f.map(|f| String::from_utf8(f.payload.to_vec()).unwrap()).map_err(|e| e.to_string()));
    }
    let all: Vec<Result<String, String>> = ["b", "c", "d", "e"].map(|s| Ok(s.to_string())).to_vec();
    assert_eq!(has, all);
}

#[tokio::test]
async fn an_acknowledged_frame_in_an_early_segment_stays() {
    an_early_segment(Duration::ZERO).await;
}

/// The same with a quarantine that is waited for.
#[tokio::test]
async fn an_acknowledged_frame_in_an_early_segment_stays_beyond_the_quarantine() {
    an_early_segment(Duration::from_secs(2000)).await;
}

/// A day of a node that writes without a break is 1.7 million segments.
#[tokio::test]
async fn the_book_stays_small_however_many_segments_wait() {
    let b = Bucket::new(11, Faults::default());
    let log = node("n", &b, LONG).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let mut last = 0;
    for i in 0..1500 {
        last = say(&t, &i.to_string()).await;
    }
    t.advance(state(last, &[])).await.unwrap();
    t.close().await.unwrap();
    for _ in 0..2 {
        log.collect_garbage().await.unwrap();
    }
    assert!(count(&log, "dblog/seg/").await > 1400);
    let book = log.objects().size("dblog/gc/book.zst").await.unwrap().unwrap();
    assert!(book < 1000, "{book} bytes");
}

/// What is left when one of two lists that have to agree is gone can't say who needs what. Nothing goes
/// that it may concern, and all else does.
#[tokio::test]
async fn a_pass_that_finds_something_missing_leaves_what_that_concerns_and_says_so() {
    let b = Bucket::new(12, Faults::default());
    let (log, other) = (node("n", &b, Duration::ZERO).await, node("m", &b, Duration::ZERO).await);
    for id in ["kv/a", "kv/busy", "kv/well"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy, well) = (log.open("kv/a").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant, other.open("kv/well").await.unwrap().tenant);
    for s in ["a", "b", "c", "d"] {
        futures::join!(say(&a, s), say(&well, s));
    }
    let mut last = 0;
    for i in 0..600 {
        last = say(&busy, &i.to_string()).await;
    }
    let shared = layer(&log, &busy, last).await;
    log.branch("kv/busy", "kv/branch", At::Now, LONG).await.unwrap();
    log.flush().await.unwrap();
    let index = log.objects().list("dblog/idx/").await.unwrap().into_iter().map(|o| o.0).min().unwrap();
    let segments = async |of: &str| log.objects().list("dblog/seg/").await.unwrap().iter().filter(|o| o.0.contains(of)).count();
    for (key, said, of_a_log) in [(index, "is gone", true), ("dblog/t/kv/busy/b/kv/branch".to_string(), "doesn't know", false), ("dblog/t/kv/branch/manifest.json".to_string(), "unreadable", false)] {
        let was = log.objects().get(&key).await.unwrap().unwrap();
        if said == "unreadable" { log.objects().put(&key, bytes("{")).await.unwrap() } else { log.objects().delete(&key).await.unwrap() }
        // It is looked at because it changed.
        if said != "unreadable" {
            log.set_retention("kv/branch", LONG).await.unwrap();
        }
        for _ in 0..2 {
            layer(&log, &busy, last).await;
        }
        let old = layer(&other, &well, 4).await;
        layer(&other, &well, 4).await;
        log.flush().await.unwrap();
        other.flush().await.unwrap();
        let (mine, theirs) = (segments("/n.").await, count(&log, "dblog/t/kv/busy/o/").await);
        for _ in 0..4 {
            let held = log.collect_garbage().await.unwrap().held;
            assert!(held.iter().any(|h| h.contains(said)), "{said}: {held:?}");
        }
        if of_a_log {
            assert_eq!(segments("/n.").await, mine, "the log without its index");
        } else {
            assert_eq!(count(&log, "dblog/t/kv/busy/o/").await, theirs, "the branch's parent: {said}");
        }
        assert!(!log.objects().exists(&old).await.unwrap(), "a tenant that has nothing to do with it: {said}");
        log.objects().put(&key, was).await.unwrap();
        let mut held = Vec::new();
        for _ in 0..3 {
            held = log.collect_garbage().await.unwrap().held;
        }
        assert_eq!(held, Vec::<String>::new(), "after {said} was put right");
    }
    assert!(log.objects().exists(&shared).await.unwrap(), "the branch needs it");
    assert_eq!(count(&log, "dblog/t/kv/busy/o/").await, 2, "and its parent has another");
    drop(a);
    assert_eq!(texts(&mut node("k", &b, Duration::ZERO).await.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d"]);
}

/// A deleted branch goes with its parent's note of it, and just then another one is made in its name.
#[tokio::test]
async fn a_branch_made_while_its_name_is_cleared_is_known_to_its_parent() {
    let b = Bucket::new(13, Faults::default());
    let slow = b.another();
    let (log, other) = (node("n", &b, Duration::ZERO).await, node("m", &slow, Duration::ZERO).await);
    log.create("kv/p", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/p").await.unwrap().tenant;
    say(&t, "one").await;
    let shared = layer(&log, &t, 1).await;
    log.branch("kv/p", "kv/x", At::Now, LONG).await.unwrap();
    log.delete("kv/x").await.unwrap();
    // Its note is there, its manifest is about to be.
    slow.hold(Some("kv/x/manifest"));
    let branch = tokio::spawn(async move { other.branch("kv/p", "kv/x", At::Now, LONG).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    for _ in 0..4 {
        log.collect_garbage().await.unwrap();
    }
    assert_eq!(count(&log, "dblog/t/kv/x/").await + count(&log, "dblog/t/kv/p/b/").await, 0);
    slow.hold(None);
    branch.await.unwrap().unwrap();
    // The parent doesn't need it any more.
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    for _ in 0..4 {
        log.collect_garbage().await.unwrap();
    }
    assert!(log.objects().exists(&shared).await.unwrap(), "the branch needs it");
    assert_eq!(log.open("kv/x").await.unwrap().state.refs, [shared]);
}

/// The sizes a manifest has are those of the objects it needs, whatever became of them since.
#[tokio::test]
async fn what_a_tenant_needs_is_known_without_asking_for_it() {
    let b = Bucket::new(14, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let mut t = log.open("kv/a").await.unwrap().tenant;
    // Layers that stay for one state or for several, some commits too large for the manifest.
    let mut refs: Vec<String> = Vec::new();
    for i in 1..=12u64 {
        let noise: Vec<u8> = (0..if i % 4 == 0 { 60_000 } else { 10 }).map(|_| rand::random()).collect();
        t.durable(t.append(&[&noise]).unwrap()).await.unwrap();
        let key = t.new_key("layer");
        log.objects().put(&key, vec![7; 1000 * i as usize].into()).await.unwrap();
        refs.push(key);
        if i % 3 == 0 {
            refs.remove(0);
        }
        let s = state(i, &refs.iter().map(String::as_str).collect::<Vec<_>>());
        if i % 5 == 0 { t.advance_ahead(s, refs.clone()).await.unwrap() } else { t.advance(s).await.unwrap() }
        if i % 4 == 0 {
            // What isn't needed any more goes, so what is there is what is needed.
            let told = t.close().await.unwrap();
            log.flush().await.unwrap();
            for _ in 0..4 {
                log.collect_garbage().await.unwrap();
            }
            let there: u64 = log.objects().list("dblog/t/kv/a/").await.unwrap().iter().map(|o| o.1).sum();
            assert_eq!(told, (there, there), "after {i} states");
            assert_eq!(log.stored_bytes("kv/a").await.unwrap(), told);
            t = log.open("kv/a").await.unwrap().tenant;
        }
    }
    t.close().await.unwrap();
    // A branch from a moment before: all of it is its parent's, but for its manifest and what was cut off.
    log.branch("kv/a", "kv/b", At::Lsn(10), LONG).await.unwrap();
    let before = log.stats();
    let (own, all) = log.stored_bytes("kv/b").await.unwrap();
    let there: u64 = log.objects().list("dblog/t/kv/b/").await.unwrap().iter().map(|o| o.1).sum();
    assert_eq!(own, there);
    assert!(all > own + 10_000, "{own} of {all}");
    let now = log.stats();
    assert_eq!((now.gets - before.gets, now.lists - before.lists), (1, 1), "one for the sizes, one for this test");
}

/// A request that was given up may arrive days later, when what it was for is gone.
#[tokio::test]
async fn an_upload_that_arrives_after_its_segment_was_collected_is_garbage_like_any() {
    let b = Bucket::new(15, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let mut last = 0;
    for i in 0..300 {
        last = say(&t, &i.to_string()).await;
    }
    let early = log.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0).min().unwrap();
    let was = log.objects().get(&early).await.unwrap().unwrap();
    layer(&log, &t, last).await;
    for i in 0..300 {
        last = say(&t, &i.to_string()).await;
    }
    layer(&log, &t, last).await;
    for _ in 0..4 {
        assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
    }
    assert!(!log.objects().exists(&early).await.unwrap());
    log.objects().put(&early, was).await.unwrap();
    for _ in 0..3 {
        assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
    }
    assert!(!log.objects().exists(&early).await.unwrap());
    say(&t, "and on").await;
}

/// Passes have found for long that nobody needs it. Then somebody puts a manifest back that does.
#[tokio::test]
async fn a_segment_is_looked_at_once_more_before_it_goes() {
    let b = Bucket::new(16, Faults::default());
    let quarantine = Duration::from_secs(1000);
    let log = node("n", &b, quarantine).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await;
    }
    let key = "dblog/t/kv/a/manifest.json";
    let was = log.objects().get(key).await.unwrap().unwrap();
    t.advance(state(4, &[])).await.unwrap();
    t.close().await.unwrap();
    let collector = node("m", &b, quarantine).await;
    for _ in 0..2 {
        collector.collect_garbage().await.unwrap();
        later(quarantine * 6 / 10);
    }
    log.objects().put(key, was).await.unwrap();
    for _ in 0..3 {
        collector.collect_garbage().await.unwrap();
        later(quarantine * 6 / 10);
    }
    assert_eq!(texts(&mut collector.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d"]);
}

/// A pass writes down what goes, and dies before it goes. The next one deletes it, though the index over
/// it stays: a later segment of its block is needed.
#[tokio::test]
async fn segments_go_after_a_pass_that_died_while_their_index_stays() {
    let b = Bucket::new(17, Faults::default());
    let quarantine = Duration::from_secs(1000);
    let log = node("n", &b, quarantine).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    for part in 0..2 {
        let mut last = 0;
        for i in 0..150 {
            last = say(&t, &i.to_string()).await;
        }
        if part == 0 {
            t.advance(state(last, &[])).await.unwrap();
        }
    }
    for _ in 0..1000 {
        if count(&log, "dblog/idx/").await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let there = count(&log, "dblog/seg/").await;
    assert_eq!((there > 280, count(&log, "dblog/idx/").await), (true, 1));
    let dying = b.another();
    let dies = node("m", &dying, quarantine).await;
    for _ in 0..2 {
        assert_eq!(dies.collect_garbage().await.unwrap().gone, 0);
        later(quarantine * 6 / 10);
    }
    dying.hold(Some("/0000000000000001.zst"));
    assert!(tokio::time::timeout(Duration::from_millis(200), dies.collect_garbage()).await.is_err());
    assert_eq!(count(&log, "dblog/seg/").await, there);
    // They wait for a quarantine as if they had been found only now.
    let next = node("o", &b, quarantine).await;
    let (mut gone, mut last) = (0, None);
    for _ in 0..4 {
        let c = next.collect_garbage().await.unwrap();
        gone += c.gone;
        last = c.next_ms;
        later(quarantine * 6 / 10);
    }
    assert!(gone > 100, "{gone} gone, and the next pass at {last:?}");
    assert_eq!((count(&log, "dblog/seg/").await as u64, count(&log, "dblog/idx/").await), (there as u64 - gone, 1));
    assert_eq!(last, None);
}

/// A restore leaves the live database as a branch of what it was, and that is purged. Whoever still needs its
/// objects pays for them, once: the oldest, and when that goes the next.
#[tokio::test]
async fn somebody_pays_for_what_is_kept_for_branches() {
    let b = Bucket::new(18, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    layer(&log, &t, 1).await;
    t.close().await.unwrap();
    // Passes until there is nothing more to do: the last that was said of `kv/a`.
    let told = async || {
        let mut by = None;
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let c = log.collect_garbage().await.unwrap();
            by = c.kept.into_iter().find(|k| k.of == "kv/a").map(|k| k.by).or(by);
        }
        by
    };
    log.branch("kv/a", "kv/z", At::Now, LONG).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3)).await;
    log.branch("kv/z", "kv/b", At::Now, LONG).await.unwrap();
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    let there = async || log.objects().list("dblog/t/kv/a/").await.unwrap().iter().filter(|(k, _)| k.contains("/o/") || k.contains("/h/")).map(|o| o.1).sum::<u64>();
    let first = told().await.unwrap();
    assert!(there().await >= 1000);
    assert_eq!(first, [("kv/z".to_string(), there().await)]);
    log.delete("kv/z").await.unwrap();
    log.flush().await.unwrap();
    assert_eq!(told().await.unwrap(), [("kv/b".to_string(), there().await)]);
    log.delete("kv/b").await.unwrap();
    log.flush().await.unwrap();
    assert_eq!((told().await.unwrap(), there().await), (vec![], 0));
}

/// Nobody hears of a bill, and the next pass can't tell, because something is damaged. Once that is put right
/// it's said.
#[tokio::test]
async fn a_bill_is_said_once_a_manifest_can_be_read_again() {
    a_bill_after_damage("dblog/t/kv/y/manifest.json", Some("not a manifest")).await;
}

/// The same if a pass could tell, but wrongly: a branch that its parent doesn't know of.
#[tokio::test]
async fn a_bill_is_said_once_a_parent_knows_its_branch_again() {
    a_bill_after_damage("dblog/t/kv/z/b/kv/y", None).await;
}

async fn a_bill_after_damage(key: &str, damaged: Option<&str>) {
    let b = Bucket::new(19, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    layer(&log, &t, 1).await;
    t.close().await.unwrap();
    log.branch("kv/a", "kv/z", At::Now, LONG).await.unwrap();
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    let pass = async || {
        later(Duration::from_secs(1));
        let c = log.collect_garbage().await.unwrap();
        c.kept.into_iter().find(|k| k.of == "kv/a")
    };
    let mut first = None;
    for _ in 0..10 {
        first = pass().await.or(first);
    }
    assert_eq!(first.unwrap().by[0].0, "kv/z");
    // It changes, by a branch that goes, and that is said to nobody.
    log.branch("kv/z", "kv/y", At::Now, LONG).await.unwrap();
    log.delete("kv/z").await.unwrap();
    log.flush().await.unwrap();
    let mut said = None;
    for _ in 0..10 {
        said = pass().await;
        if said.is_some() {
            break;
        }
    }
    assert_eq!(said.unwrap().by[0].0, "kv/y");
    // So that the branch is looked at.
    log.set_retention("kv/y", LONG * 2).await.unwrap();
    log.flush().await.unwrap();
    let was = log.objects().get(key).await.unwrap().unwrap();
    match damaged {
        Some(d) => log.objects().put(key, bytes(d)).await.unwrap(),
        None => log.objects().delete(key).await.unwrap(),
    }
    for _ in 0..3 {
        assert_eq!(pass().await, None);
    }
    log.objects().put(key, was).await.unwrap();
    assert_eq!(pass().await.expect("said again").by[0].0, "kv/y");
}

/// A tenant that sleeps with a state, and one before it that its history keeps for an hour.
async fn asleep_with_history(log: &Arc<Log>) {
    log.create("kv/a", state(0, &[]), Duration::from_secs(3600)).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    // (So close to the one before, it isn't kept. What a frame after it names is.)
    let key = t.new_key("layer");
    log.objects().put(&key, bytes(&"x".repeat(1000))).await.unwrap();
    t.advance_ahead(state(1, &[&key]), vec![key]).await.unwrap();
    say(&t, "two").await;
    layer(log, &t, 2).await;
    t.close().await.unwrap();
    log.flush().await.unwrap();
}

/// Its history grows old while it sleeps. Whoever counts what it stores hears of it, and once more, since the first
/// time may have been lost; then nothing is said, and nothing asked for, any more.
#[tokio::test]
async fn a_sleeping_tenant_whose_history_got_shorter_is_told_with_what_it_stores() {
    let b = Bucket::new(20, Faults::default());
    let quarantine = Duration::from_secs(1000);
    let log = node("n", &b, quarantine).await;
    asleep_with_history(&log).await;
    let before = log.stored_bytes("kv/a").await.unwrap().0;
    later(quarantine);
    assert_eq!(log.collect_garbage().await.unwrap().shorter, [], "it is an hour old before it goes");
    later(Duration::from_secs(3600));
    let first = log.collect_garbage().await.unwrap().shorter;
    let now = log.stored_bytes("kv/a").await.unwrap().0;
    assert!(now + 1000 <= before, "{now} of {before}");
    assert_eq!(first, [("kv/a".to_string(), now)]);
    assert_eq!(log.collect_garbage().await.unwrap().shorter, []);
    let c = {
        later(quarantine);
        log.collect_garbage().await.unwrap()
    };
    assert_eq!(c.shorter, first, "once more");
    for _ in 0..4 {
        later(quarantine);
        assert_eq!(log.collect_garbage().await.unwrap().shorter, []);
    }
    assert_eq!(log.collect_garbage().await.unwrap().next_ms, None);
    // Nor when a pass looks at it for another reason.
    log.set_retention("kv/a", LONG).await.unwrap();
    log.flush().await.unwrap();
    later(quarantine);
    assert_eq!(log.collect_garbage().await.unwrap().shorter, []);
}

/// Somebody changes the manifest while a pass is about to make it shorter: that one stays, and nothing is said of
/// what isn't so.
#[tokio::test]
async fn a_history_that_did_not_get_shorter_after_all_is_not_told() {
    let b = Bucket::new(21, Faults::default());
    let slow = b.another();
    let quarantine = Duration::from_secs(1000);
    let (log, late) = (node("n", &b, quarantine).await, node("m", &slow, quarantine).await);
    asleep_with_history(&log).await;
    let before = log.stored_bytes("kv/a").await.unwrap().0;
    later(Duration::from_secs(4600));
    slow.hold(Some("kv/a/manifest"));
    let (c, ()) = futures::join!(late.collect_garbage(), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        log.set_retention("kv/a", LONG).await.unwrap();
        slow.hold(None);
    });
    assert_eq!(c.unwrap().shorter, []);
    // (But for the digits of the retention.)
    assert!(log.stored_bytes("kv/a").await.unwrap().0.abs_diff(before) < 10);
    log.flush().await.unwrap();
    later(quarantine);
    for (_, own) in log.collect_garbage().await.unwrap().shorter {
        assert_eq!(own, log.stored_bytes("kv/a").await.unwrap().0);
    }
}

const fn hours(n: u64) -> Duration {
    Duration::from_secs(n * 3600)
}

/// A pass whose list of `what` takes nine hours, and what happens meanwhile. (The segments are listed before any manifest is read.)
async fn a_pass_of_nine_hours(slow: &Arc<Bucket>, log: &Arc<Log>, what: &str, meanwhile: impl Future<Output = ()>) {
    slow.hold(Some(what));
    let pass = tokio::spawn({
        let log = log.clone();
        async move { log.collect_garbage().await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    meanwhile.await;
    later(hours(9));
    slow.hold(None);
    pass.await.unwrap();
}

/// The quarantine counts from when something was found unneeded, and not from when the pass began that found it: whoever began to read it
/// before has as long as ever.
#[tokio::test]
async fn the_quarantine_is_whole_however_long_a_pass_takes() {
    let b = Bucket::new(41, Faults::default());
    let slow = b.another();
    let (one, two) = (node("n1", &b, hours(10)).await, start("n2", slow.objects(), LogConfig { quarantine: hours(10), ..quick() }).await);
    one.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = one.open("kv/a").await.unwrap().tenant;
    for i in 0..5 {
        say(&t, &i.to_string()).await;
    }
    one.flush().await.unwrap();
    let there = count(&one, "dblog/seg/").await;
    assert!(there > 0);
    a_pass_of_nine_hours(&slow, &two, "dblog/seg", async {
        layer(&one, &t, 5).await;
        t.close().await.unwrap();
    })
    .await;
    later(hours(1));
    two.collect_garbage().await.unwrap();
    assert!(count(&one, "dblog/seg/").await >= there, "they weren't needed any more for an hour");
    later(hours(9));
    two.collect_garbage().await.unwrap();
    assert_eq!(count(&one, "dblog/seg/").await, 0);
}

/// The same for history whose time is over.
#[tokio::test]
async fn history_that_a_long_pass_cuts_waits_as_long_as_any() {
    let b = Bucket::new(42, Faults::default());
    let slow = b.another();
    let (one, two) = (node("n1", &b, hours(10)).await, start("n2", slow.objects(), LogConfig { quarantine: hours(10), ..quick() }).await);
    asleep_with_history(&one).await;
    two.collect_garbage().await.unwrap();
    later(hours(6));
    let layers = async || one.objects().list("dblog/t/kv/a/o/").await.unwrap().len();
    assert_eq!(layers().await, 2);
    a_pass_of_nine_hours(&slow, &two, "dblog/seg", async {}).await;
    later(hours(1));
    two.collect_garbage().await.unwrap();
    assert_eq!(layers().await, 2, "its manifest let go of one an hour ago");
    later(hours(10));
    two.collect_garbage().await.unwrap();
    assert_eq!(layers().await, 1);
}

/// The same for what is found in the list of a tenant's objects. And if it's that list that takes long, nothing is put off: there is new
/// garbage in it each time, so the tenant is listed again, and each time the old would be found anew.
#[tokio::test]
async fn garbage_that_is_listed_waits_as_long_as_any_and_no_longer() {
    for (i, (slowly, whole)) in [("dblog/seg", true), ("dblog/t/kv/a", false)].into_iter().enumerate() {
        let b = Bucket::new(43 + i as u64, Faults::default());
        let (first, slow) = (b.another(), b.another());
        let cfg = LogConfig { quarantine: hours(10), ..quick() };
        let (one, two) = (start("n1", first.objects(), cfg.clone()).await, start("n2", slow.objects(), cfg).await);
        one.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
        let t = one.open("kv/a").await.unwrap().tenant;
        for s in ["a", "b", "c"] {
            // The third names the log.
            say(&t, s).await;
        }
        let left = t.new_key("layer");
        b.objects().put(&left, bytes("x")).await.unwrap();
        // What its owner had under way when it died: whoever has the tenant next has it searched for.
        let garbage = async |n: u64| b.objects().put(&format!("dblog/t/kv/a/o/layer-{:x}-00000000-{n}", (Tuning::DEFAULT.clock)() + AHEAD.get()), bytes("x")).await.unwrap();
        first.die();
        later(hours(6));
        two.open("kv/a").await.unwrap().tenant.close().await.unwrap();
        two.flush().await.unwrap();
        two.collect_garbage().await.unwrap();
        later(hours(6));
        garbage(1).await;
        a_pass_of_nine_hours(&slow, &two, slowly, async {}).await;
        garbage(2).await;
        later(hours(1));
        two.collect_garbage().await.unwrap();
        assert_eq!(b.objects().exists(&left).await.unwrap(), whole, "ten hours after that pass began, {slowly}");
        later(hours(9));
        two.collect_garbage().await.unwrap();
        assert!(!b.objects().exists(&left).await.unwrap(), "{slowly}");
    }
}

/// A deleted tenant's turn comes while a branch has let go of something of its only just: whoever reads the branch as it was has as long
/// as ever.
#[tokio::test]
async fn what_a_branch_let_go_of_waits_though_its_parent_was_deleted_long_ago() {
    let b = Bucket::new(46, Faults::default());
    let log = node("n", &b, hours(10)).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    let shared = layer(&log, &t, 1).await;
    t.close().await.unwrap();
    log.branch("kv/a", "kv/b", At::Now, Duration::ZERO).await.unwrap();
    log.delete("kv/a").await.unwrap();
    later(hours(9));
    let t = log.open("kv/b").await.unwrap().tenant;
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    log.flush().await.unwrap();
    let there = async || log.objects().exists(&shared).await.unwrap();
    for _ in 0..4 {
        later(hours(2));
        log.collect_garbage().await.unwrap();
        assert!(there().await, "the branch let go of it less than ten hours ago");
    }
    for _ in 0..3 {
        later(hours(2));
        log.collect_garbage().await.unwrap();
    }
    assert!(!there().await);
    t.close().await.unwrap();
    log.delete("kv/b").await.unwrap();
    for _ in 0..4 {
        later(hours(10));
        log.collect_garbage().await.unwrap();
    }
    assert_eq!(log.objects().list("dblog/t/").await.unwrap(), []);
}

/// Storage refuses to delete one object, over and over. That is its own affair: what else is garbage goes, and passes end well.
#[tokio::test]
async fn an_object_that_cannot_be_deleted_holds_nobody_else_up() {
    let b = Bucket::new(47, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    let mut open = Vec::new();
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
        open.push(log.open(id).await.unwrap().tenant);
    }
    let there = async |key: &String| log.objects().exists(key).await.unwrap();
    let mut old = Vec::new();
    for t in &open {
        say(t, "one").await;
        old.push(layer(&log, t, 1).await);
    }
    *b.undeletable.lock() = Some(old[0].clone());
    let mut more = 1;
    for round in 0..4 {
        more += 1;
        for t in &open {
            say(t, "more").await;
            old.push(layer(&log, t, more).await);
        }
        log.flush().await.unwrap();
        // (The first that meets it may say so. It's in the book then.)
        let first = log.collect_garbage().await;
        assert!(round == 0 || first.is_ok(), "round {round}: {first:?}");
        log.collect_garbage().await.unwrap_or_else(|e| panic!("round {round}: {e:?}"));
        log.collect_garbage().await.unwrap();
        for (i, key) in old.iter().enumerate().take(old.len() - 2) {
            assert_eq!(there(key).await, i == 0, "round {round}: object {i}");
        }
    }
    *b.undeletable.lock() = None;
    log.collect_garbage().await.unwrap();
    assert!(!there(&old[0]).await, "it was forgotten meanwhile");
}
