//! What the products rely on, one thing at a time.

mod common;

use common::*;
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const T: &str = "sqlite/a";
const HOUR: Duration = Duration::from_secs(3600);

async fn node(name: &str, b: &Arc<Bucket>) -> Arc<Log> {
    Log::start(name, b.objects(), quick()).await.unwrap()
}

/// Collects garbage with a quarantine a twentieth as long as that of the nodes that a test is about: a fence is
/// gone after one and a half of theirs.
async fn collector(b: &Arc<Bucket>, theirs: Duration) -> Arc<Log> {
    Log::start("gc", b.objects(), LogConfig { quarantine: theirs / 20, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// Until its commits go into the node's log: the first two go into the manifest, the third names it there.
async fn say_abc(t: &Tenant) {
    for s in ["a", "b", "c"] {
        say(t, s).await;
    }
}

async fn round_trip(objects: Objects) {
    let log = Log::start("n1", objects.clone(), quick()).await.unwrap();
    assert!(matches!(log.open(T).await, Err(Error::NotFound(_))));
    log.create(T, state(0, &[]), HOUR).await.unwrap();
    assert!(matches!(log.create(T, state(0, &[]), HOUR).await, Err(Error::Exists(_))));
    let mut o = log.open(T).await.unwrap();
    assert_eq!((o.state.clone(), texts(&mut o).await.len()), (state(0, &[]), 0));
    let t = o.tenant;
    assert_eq!(t.append(&[b"on", b"e"]).unwrap(), 1);
    assert_eq!(t.append(&[]).unwrap(), 2);
    assert_eq!(t.append(&[b"three"]).unwrap(), 3);
    t.durable(3).await.unwrap();
    let key = t.new_key("layer");
    assert_ne!(key, t.new_key("layer"));
    log.objects().put(&key, bytes("a layer")).await.unwrap();
    t.advance(state(2, &[&key])).await.unwrap();
    assert_eq!(say(&t, "four").await, 4);
    t.close().await.unwrap();
    // Another process, after a clean end.
    let next = Log::start("n1", objects, quick()).await.unwrap();
    let mut o = next.open(T).await.unwrap();
    assert_eq!(o.state, state(2, &[&key]));
    let f = frames(&mut o).await;
    assert_eq!(f.iter().map(|f| (f.lsn, &f.payload[..])).collect::<Vec<_>>(), [(3, &b"three"[..]), (4, b"four")]);
    assert!(f[0].at_ms <= f[1].at_ms);
    assert_eq!(o.tenant.append(&[b"five"]).unwrap(), 5);
    next.flush().await.unwrap();
    o.tenant.close().await.unwrap();
}

#[tokio::test]
async fn a_tenant_comes_back_as_it_was_closed_in_memory_and_in_a_directory() {
    round_trip(Bucket::new(1, Faults::default()).objects()).await;
    let dir = tempfile::tempdir().unwrap();
    round_trip(Objects::new(&StorageConfig::Local(dir.path().into())).unwrap()).await;
}

#[tokio::test]
async fn a_crash_loses_nothing_acknowledged_and_a_former_owner_can_commit_nothing() {
    let b = Bucket::new(2, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    for t in [T, "sqlite/other"] {
        one.create(t, state(0, &[]), HOUR).await.unwrap();
    }
    let (old, other) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    for i in 0..600 {
        // Past two indexes of the log.
        say(if i % 100 == 0 { &old } else { &other }, &format!("{i}")).await;
    }
    let mut o = two.open(T).await.unwrap();
    assert_eq!(texts(&mut o).await, ["0", "100", "200", "300", "400", "500"]);
    let lsn = old.append(&[b"too late"]).unwrap();
    assert!(matches!(old.durable(lsn).await, Err(Error::Fenced(_))));
    old.fenced().await;
    assert!(matches!(old.append(&[b"x"]), Err(Error::Fenced(_))));
    // The other tenant of that log goes on in it.
    say(&other, "still here").await;
    say(&o.tenant, "new").await;
    drop((one, other, o));
    let three = node("n3", &b).await;
    assert_eq!(texts(&mut three.open(T).await.unwrap()).await, ["0", "100", "200", "300", "400", "500", "new"]);
    let all = texts(&mut three.open("sqlite/other").await.unwrap()).await;
    assert_eq!((all.len(), all.last().unwrap().as_str()), (595, "still here"));
}

#[tokio::test]
async fn a_former_owner_cannot_store_a_state_either() {
    let b = Bucket::new(3, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let old = one.open(T).await.unwrap().tenant;
    say(&old, "a").await;
    // One that only reads doesn't keep it from anything, the first that writes does.
    let (reader, mut o) = (two.open(T).await.unwrap().tenant, node("n3", &b).await.open(T).await.unwrap());
    say(&old, "b").await;
    drop(o);
    o = two.open(T).await.unwrap();
    assert_eq!(texts(&mut o).await, ["a", "b"]);
    reader.fenced().await;
    assert_eq!(say(&o.tenant, "c").await, 3);
    assert!(matches!(old.advance(state(1, &[])).await, Err(Error::Fenced(_))));
    old.fenced().await;
}

#[tokio::test]
async fn opening_again_in_the_same_process_fences_the_first_handle() {
    let b = Bucket::new(4, Faults::default());
    let log = node("n1", &b).await;
    log.create(T, state(0, &[]), HOUR).await.unwrap();
    // With its commits in the manifest, and in the log.
    for (n, had) in [1, 5].into_iter().zip([0, 2]) {
        let first = log.open(T).await.unwrap().tenant;
        for i in 0..n {
            say(&first, &i.to_string()).await;
        }
        let mut o = log.open(T).await.unwrap();
        assert_eq!(texts(&mut o).await.len(), had + n);
        first.fenced().await;
        say(&o.tenant, "x").await;
        drop(first);
        say(&o.tenant, "y").await;
        o.tenant.close().await.unwrap();
        // Two of each round are new to the next.
        if n == 1 {
            let mut o = log.open(T).await.unwrap();
            assert_eq!(texts(&mut o).await, ["0", "x", "y"]);
            o.tenant.advance(state(1, &[])).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_change_of_retention_from_another_node_does_not_fence_the_owner() {
    let b = Bucket::new(5, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    say(&t, "a").await;
    let made = two.oldest_ms(T).await.unwrap();
    two.set_retention(T, Duration::ZERO).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    say(&t, "b").await;
    t.advance(state(2, &[])).await.unwrap();
    // The history is gone with the next state after it.
    say(&t, "c").await;
    t.advance(state(3, &[])).await.unwrap();
    assert!(two.oldest_ms(T).await.unwrap() > made);
    assert!(matches!(two.branch(T, "sqlite/b", At::Lsn(1), HOUR).await, Err(Error::OutOfHistory(_))));
}

/// Frames may name objects, when the state before them does.
#[tokio::test]
async fn what_frames_name_ahead_is_there_as_long_as_they_are() {
    let b = Bucket::new(8, Faults::default());
    let one = Log::start("n1", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    say(&t, "1").await;
    // The first state of a history always stays, the next ones only if enough lies between.
    t.advance(state(1, &[])).await.unwrap();
    let key = t.new_key("layer");
    one.objects().put(&key, bytes("x")).await.unwrap();
    t.advance_ahead(state(1, &[&key]), vec![key.clone()]).await.unwrap();
    // Merged, say, before anything came after it.
    t.advance(state(1, &[&key])).await.unwrap();
    say(&t, &format!("in {key}")).await;
    t.advance(state(2, &[])).await.unwrap();
    say(&t, "3").await;
    // Stored in the same request as the close.
    let puts = one.stats().puts;
    t.close_with(Some(state(3, &[]))).await.unwrap();
    assert_eq!(one.stats().puts - puts, 1);
    for _ in 0..3 {
        one.collect_garbage().await.unwrap();
    }
    assert!(one.objects().exists(&key).await.unwrap(), "a restore to 2 may need it");
    one.branch(T, "sqlite/b", At::Lsn(2), HOUR).await.unwrap();
    let mut o = one.open("sqlite/b").await.unwrap();
    // From the last state that was kept.
    assert_eq!(o.state, State { refs: vec![key.clone()], ..state(0, &[]) });
    assert_eq!(texts(&mut o).await, ["1".to_string(), format!("in {key}")]);
    assert_eq!(one.open(T).await.unwrap().state.covered, 3);
}

#[tokio::test]
async fn a_branch_has_the_parent_at_any_moment_of_its_history() {
    let b = Bucket::new(6, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    let mut at = Vec::new();
    for i in 1..=6u64 {
        // Big enough that some of it goes into objects of the tenant's own.
        let noise: String = (0..40_000).map(|_| char::from(rand::Rng::gen_range(&mut rand::thread_rng(), 'a'..='z') as u8)).collect();
        say(&t, &format!("{i} {noise}")).await;
        tokio::time::sleep(Duration::from_millis(4)).await;
        at.push(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64);
        tokio::time::sleep(Duration::from_millis(4)).await;
        if i % 2 == 0 {
            let key = t.new_key("layer");
            one.objects().put(&key, bytes("x")).await.unwrap();
            t.advance(state(i, &[&key])).await.unwrap();
        }
    }
    let numbers = |v: Vec<String>, covered: Lsn| (1..=covered).map(|n| n.to_string()).chain(v.into_iter().map(|s| s.split(' ').next().unwrap().to_string())).collect::<Vec<_>>();
    // From the node that has it open and from another one.
    for (n, log) in [&one, &two].into_iter().enumerate() {
        for i in 1..=6usize {
            for (how, moment) in [("ms", At::Ms(at[i - 1])), ("lsn", At::Lsn(i as u64)), ("now", At::Now)] {
                let to = format!("sqlite/b-{n}-{i}-{how}");
                log.branch(T, &to, moment, HOUR).await.unwrap();
                let mut o = log.open(&to).await.unwrap();
                let last = if how == "now" { 6 } else { i };
                let covered = o.state.covered;
                assert_eq!(numbers(texts(&mut o).await, covered), (1..=last).map(|n| n.to_string()).collect::<Vec<_>>(), "{to}");
                // It goes on by itself.
                assert_eq!(say(&o.tenant, "own").await, last as u64 + 1);
            }
        }
    }
    assert!(matches!(one.branch(T, "sqlite/b-0-1-ms", At::Now, HOUR).await, Err(Error::Exists(_))));
    assert!(matches!(one.branch(T, "sqlite/x", At::Lsn(7), HOUR).await, Err(Error::OutOfHistory(_))));
    assert!(matches!(one.branch(T, "sqlite/x", At::Ms(one.oldest_ms(T).await.unwrap() - 1), HOUR).await, Err(Error::OutOfHistory(_))));
    assert!(matches!(one.branch(T, "sqlite/x", At::Ms(i64::MAX), HOUR).await, Err(Error::OutOfHistory(_))));
    assert_eq!(say(&t, "7").await, 7);
}

#[tokio::test(start_paused = true)]
async fn a_frame_is_acknowledged_only_with_those_before_it() {
    let b = Bucket::new(7, Faults::default());
    let (first, second) = (b.another(), b.another());
    let one = Log::start("n1", first.objects(), quick()).await.unwrap();
    let two = Log::start("n2", second.objects(), quick()).await.unwrap();
    for id in [T, "sqlite/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (lost, t) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    for t in [&lost, &t] {
        say_abc(t).await;
    }
    // The first segment is on its way for long, the second is stored.
    first.hold(Some("/0000000000000001.zst"));
    lost.append(&[b"lost"]).unwrap();
    t.append(&[b"d"]).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let b2 = t.append(&[b"e"]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(b.objects().list("dblog/seg/").await.unwrap().len(), 1);
    assert!(tokio::time::timeout(Duration::from_millis(30), t.durable(b2)).await.is_err(), "acknowledged with a frame before it on its way");
    // Another node takes one tenant: its fence gets the first segment's number.
    assert_eq!(texts(&mut two.open(T).await.unwrap()).await, ["a", "b", "c"]);
    // Were the node to die now, neither frame of the other tenant counts.
    two.branch("sqlite/other", "sqlite/then", At::Now, HOUR).await.unwrap();
    assert_eq!(texts(&mut two.open("sqlite/then").await.unwrap()).await, ["a", "b", "c"]);
    // What the fence kept out goes up again, behind the second segment. Until it's there the second's
    // frame isn't acknowledged either.
    first.hold(Some("/0000000000000003.zst"));
    assert!(tokio::time::timeout(Duration::from_millis(100), t.durable(b2)).await.is_err(), "acknowledged with a frame before it on its way again");
    first.hold(None);
    tokio::time::timeout(Duration::from_secs(10), t.durable(b2)).await.unwrap().unwrap();
    assert!(matches!(lost.durable(4).await, Err(Error::Fenced(_))));
    first.die();
    assert_eq!(texts(&mut two.open("sqlite/other").await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

#[tokio::test]
async fn a_branch_of_a_tenant_closed_meanwhile_misses_nothing() {
    let b = Bucket::new(8, Faults::default());
    let slow = b.another();
    let (one, two) = (node("n1", &b).await, Log::start("n2", slow.objects(), quick()).await.unwrap());
    for id in [T, "sqlite/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    say_abc(&t).await;
    say(&t, "d").await;
    // It has read that the tenant is open, and is about to look into the owner's log.
    slow.hold(Some("dblog/idx"));
    let branch = tokio::spawn(async move { two.branch(T, "sqlite/b", At::Now, HOUR).await.map(|()| two) });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The log's index is written without the tenant, which is closed.
    t.close().await.unwrap();
    for i in 0..300 {
        say(&other, &format!("{i}")).await;
    }
    while b.objects().list("dblog/idx/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    slow.hold(None);
    let two = branch.await.unwrap().unwrap();
    assert_eq!(texts(&mut two.open("sqlite/b").await.unwrap()).await, ["a", "b", "c", "d"]);
}

#[tokio::test]
async fn a_first_commit_whose_answer_is_lost_is_stored_once() {
    let b = Bucket::new(9, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    b.faults.lock().unanswered = 1.0;
    let lsn = t.append(&[b"a"]).unwrap();
    // It is there, but the owner can't know. Someone changes the retention on top of it.
    while !String::from_utf8(b.objects().get("dblog/t/sqlite/a/manifest.json").await.unwrap().unwrap().to_vec()).unwrap().contains("pieces") {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let _ = two.set_retention(T, Duration::from_secs(60)).await;
    b.faults.lock().unanswered = 0.0;
    t.durable(lsn).await.unwrap();
    say(&t, "b").await;
    t.close().await.unwrap();
    assert_eq!(texts(&mut two.open(T).await.unwrap()).await, ["a", "b"]);
}

#[tokio::test]
async fn of_two_that_opened_it_the_first_to_write_has_it() {
    let b = Bucket::new(10, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let theirs = two.open(T).await.unwrap().tenant;
    assert_eq!(say(&theirs, "0").await, 1);
    // Also if they had it before, and only go on.
    let mine = one.open(T).await.unwrap().tenant;
    assert_eq!(say(&theirs, "a").await, 2);
    let lsn = mine.append(&[b"never"]).unwrap();
    assert!(matches!(mine.durable(lsn).await, Err(Error::Fenced(_))));
    theirs.close().await.unwrap();
    assert_eq!(texts(&mut one.open(T).await.unwrap()).await, ["0", "a"]);
}

#[tokio::test]
async fn fencing_a_tenant_stops_whoever_has_it() {
    let b = Bucket::new(11, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    // One that only read so far, one whose commits go into the manifest, one that writes to its log.
    for (n, had) in [(0, 0), (1, 0), (5, 1)] {
        let t = one.open(T).await.unwrap().tenant;
        for i in 0..n {
            say(&t, &i.to_string()).await;
        }
        two.fence(T).await.unwrap();
        let lsn = t.append(&[b"lost"]).unwrap();
        assert!(matches!(t.durable(lsn).await, Err(Error::Fenced(_))));
        assert_eq!(texts(&mut two.open(T).await.unwrap()).await.len(), had + n);
    }
}

/// Others that open it all the time, here too, don't keep it from being taken from whoever had it. What
/// that owner has in its log goes to storage of the tenant's own first, which takes a while.
#[tokio::test(start_paused = true)]
async fn a_fence_ends_while_others_go_on_opening() {
    let (one, two, t, long) = with_an_owner_that_logs().await;
    let opening: Vec<_> = (0..3)
        .map(|_| {
            let two = two.clone();
            tokio::spawn(async move {
                loop {
                    drop(two.open(T).await.unwrap());
                }
            })
        })
        .collect();
    two.fence(T).await.unwrap();
    opening.iter().for_each(|o| o.abort());
    let lsn = t.append(&[b"lost"]).unwrap();
    assert!(matches!(t.durable(lsn).await, Err(Error::Fenced(_))));
    assert!(texts(&mut one.open(T).await.unwrap()).await == ["a", "b", "c", &long]);
}

#[tokio::test(start_paused = true)]
async fn two_fences_at_once_both_end() {
    let (one, two, t, long) = with_an_owner_that_logs().await;
    let (x, y) = futures::join!(two.fence(T), two.fence(T));
    x.and(y).unwrap();
    let lsn = t.append(&[b"lost"]).unwrap();
    assert!(matches!(t.durable(lsn).await, Err(Error::Fenced(_))));
    assert!(texts(&mut one.open(T).await.unwrap()).await == ["a", "b", "c", &long]);
}

async fn with_an_owner_that_logs() -> (Arc<Log>, Arc<Log>, Tenant, String) {
    let b = Bucket::new(12, Faults { latency: Duration::from_millis(25), ..Default::default() });
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    say_abc(&t).await;
    // Too long for the manifest, packed too.
    let mut n = 1u64;
    let long: String = (0..100_000).map(|_| { n = n.wrapping_mul(6364136223846793005).wrapping_add(1); (b'a' + (n >> 33) as u8 % 26) as char }).collect();
    say(&t, &long).await;
    (one, two, t, long)
}

/// The owner's epoch is the same when it's back in its log: that isn't what tells.
#[tokio::test]
async fn a_branch_misses_nothing_of_a_tenant_that_left_its_log_and_came_back() {
    let b = Bucket::new(12, Faults::default());
    let slow = b.another();
    let (one, two) = (node("n1", &b).await, Log::start("n2", slow.objects(), quick()).await.unwrap());
    for id in [T, "sqlite/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    say_abc(&t).await;
    say(&t, "d").await;
    // It has read the manifest that names the log, and is about to look there.
    slow.hold(Some("dblog/idx"));
    let branch = tokio::spawn(async move { two.branch(T, "sqlite/b", At::Now, HOUR).await.map(|()| two) });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // With all in the manifest the tenant isn't in the log any more. Then it is again.
    t.advance(state(0, &[])).await.unwrap();
    for s in ["e", "f", "g"] {
        say(&t, s).await;
    }
    for i in 0..300 {
        say(&other, &format!("{i}")).await;
    }
    while b.objects().list("dblog/idx/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    slow.hold(None);
    let two = branch.await.unwrap().unwrap();
    assert_eq!(texts(&mut two.open("sqlite/b").await.unwrap()).await, ["a", "b", "c", "d", "e", "f", "g"]);
}

/// Garbage collection takes the fence away after the quarantine. A former owner that was quiet since
/// then finds its next number free, and acknowledges.
#[tokio::test]
async fn a_former_owner_that_was_quiet_for_longer_than_the_quarantine_acknowledges_nothing() {
    let b = Bucket::new(2, Faults::default());
    let cfg = LogConfig { quarantine: Duration::from_secs(1), ..quick() };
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
        tokio::time::sleep(Duration::from_millis(500)).await;
        two.collect_garbage().await.unwrap();
    }
    let told = old.durable(old.append(&[b"lost"]).unwrap()).await;
    let has = texts(&mut two.open("kv/a").await.unwrap()).await;
    assert!(told.is_err() || has.iter().any(|f| f == "lost"), "acknowledged by a former owner, and not there: {has:?}");
}

/// The answer was lost, and by the time storage is back someone else has the tenant, commit and all. Told
/// that it isn't stored, a client would do it twice.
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
    assert_eq!(has, ["once"]);
    told.expect("the next owner has it, and its manifest says so");
}

/// Its frame is in a segment on its way when the tenant is opened again here, and the first handle
/// can't hear any more how that ends.
#[tokio::test]
async fn a_commit_nobody_can_tell_of_is_told_as_that() {
    let b = Bucket::new(13, Faults::default());
    let log = node("n1", &b).await;
    log.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = log.open(T).await.unwrap().tenant;
    say_abc(&t).await;
    say(&t, "d").await;
    b.hold(Some("dblog/seg"));
    let sent = t.append(&[b"e"]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = tokio::spawn({
        let log = log.clone();
        async move { log.open(T).await.unwrap() }
    });
    assert!(matches!(t.durable(sent).await, Err(Error::Unknown(_))));
    b.hold(None);
    assert_eq!(texts(&mut again.await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

#[tokio::test(start_paused = true)]
async fn a_log_that_was_quiet_for_long_goes_on_with_all_its_tenants() {
    let b = Bucket::new(14, Faults::default());
    let log = Log::start("n1", b.objects(), LogConfig::default()).await.unwrap();
    let mut open = Vec::new();
    for i in 0..5 {
        let id = format!("sqlite/{i}");
        log.create(&id, state(0, &[]), HOUR).await.unwrap();
        open.push(log.open(&id).await.unwrap().tenant);
        say_abc(&open[i]).await;
        say(&open[i], "d").await;
    }
    for days in [1u32, 3] {
        tokio::time::sleep(HOUR * 24 * days).await;
        futures::future::join_all(open.iter().map(|t| say(t, "later"))).await;
        futures::future::join_all(open.iter().map(|t| say(t, "and on"))).await;
    }
    drop(open);
    let next = node("n2", &b).await;
    for i in 0..5 {
        assert_eq!(texts(&mut next.open(&format!("sqlite/{i}")).await.unwrap()).await.len(), 8);
    }
}

/// Its upload hung for so long that the fence it should have met has come and gone.
#[tokio::test]
async fn a_segment_that_arrives_after_its_fence_is_gone_is_not_acknowledged() {
    let b = Bucket::new(15, Faults::default());
    let first = b.another();
    let cfg = LogConfig { quarantine: Duration::from_secs(1), ..quick() };
    let one = Log::start("n1", first.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", b.objects(), cfg).await.unwrap();
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let old = one.open(T).await.unwrap().tenant;
    say_abc(&old).await;
    say(&old, "d").await;
    first.hold(Some("dblog/seg"));
    let lsn = old.append(&[b"lost"]).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let new = two.open(T).await.unwrap().tenant;
    say(&new, "e").await;
    new.close().await.unwrap();
    let gc = collector(&b, Duration::from_secs(1)).await;
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        gc.collect_garbage().await.unwrap();
    }
    assert_eq!(b.objects().list("dblog/seg/").await.unwrap(), []);
    first.hold(None);
    assert!(old.durable(lsn).await.is_err());
    assert_eq!(texts(&mut two.open(T).await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

/// The tenant commits into its manifest, no answer comes, and before it asks again another tenant's
/// upload meets the fence that names it. Of the log the fence says all; of the manifest it doesn't.
#[tokio::test]
async fn a_fence_does_not_say_that_a_commit_into_the_manifest_is_not_stored() {
    let b = Bucket::new(16, Faults::default());
    let cfg = LogConfig { quarantine: Duration::from_secs(4), ..quick() };
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", b.objects(), cfg).await.unwrap();
    for id in [T, "sqlite/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    for t in [&t, &other] {
        say_abc(t).await;
        say(t, "d").await;
    }
    // Quiet for so long that the next commit goes into the manifest again; the other's is past that.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for s in ["e", "f"] {
        say(&other, s).await;
    }
    b.faults.lock().unanswered = 1.0;
    let lsn = t.append(&[b"stored"]).unwrap();
    // Until the next try is far enough away.
    tokio::time::sleep(Duration::from_millis(800)).await;
    b.faults.lock().unanswered = 0.0;
    let has = texts(&mut two.open(T).await.unwrap()).await;
    assert_eq!(has, ["a", "b", "c", "d", "stored"]);
    say(&other, "g").await;
    let told = t.durable(lsn).await;
    assert!(matches!(told, Ok(()) | Err(Error::Unknown(_))), "it is stored, and told as {told:?}");
}

/// Two tenants of a dead node are taken over at a time, the second asked for once the first has read
/// the log's indexes, of which it kept only what is its own.
#[tokio::test]
async fn a_takeover_beside_another_misses_nothing() {
    let b = Bucket::new(17, Faults::default());
    let slow = b.another();
    let one = node("n1", &b).await;
    let ids = ["sqlite/x", "sqlite/y"];
    let mut open = Vec::new();
    for id in ids {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
        open.push(one.open(id).await.unwrap().tenant);
        say_abc(open.last().unwrap()).await;
    }
    for i in 0..300 {
        say(&open[i % 2], &i.to_string()).await;
    }
    while b.objects().list("dblog/idx/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let last = b.objects().list("dblog/seg/").await.unwrap().len();
    drop((open, one));
    let two = Log::start("n2", slow.objects(), quick()).await.unwrap();
    // The first is about to put its fence.
    slow.hold(Some(&format!("{:016}.zst", last + 1)));
    let take = |id: &'static str| {
        let two = two.clone();
        tokio::spawn(async move { texts(&mut two.open(id).await.unwrap()).await.len() })
    };
    let x = take(ids[0]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let y = take(ids[1]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    slow.hold(None);
    assert_eq!((x.await.unwrap(), y.await.unwrap()), (153, 153));
}

/// A database that somebody only reads from is open for a day beside one that writes. If the node dies,
/// whoever takes it over doesn't read a day of its log.
#[tokio::test]
async fn a_tenant_that_is_only_read_from_does_not_hold_a_takeover_up() {
    let b = Bucket::new(18, Faults::default());
    let one = node("n1", &b).await;
    for id in [T, "sqlite/busy"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (quiet, busy) = (one.open(T).await.unwrap().tenant, one.open("sqlite/busy").await.unwrap().tenant);
    say_abc(&quiet).await;
    say(&quiet, "d").await;
    // What follows takes minutes on a node, and less than a second here.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    say_abc(&busy).await;
    // Twenty indexes' worth.
    for i in 0..5200 {
        say(&busy, &i.to_string()).await;
    }
    one.flush().await.unwrap();
    drop((quiet, busy, one));
    let two = node("n2", &b).await;
    let before = two.stats();
    assert_eq!(texts(&mut two.open(T).await.unwrap()).await, ["a", "b", "c", "d"]);
    let quiet = two.stats().gets - before.gets;
    assert_eq!(texts(&mut two.open("sqlite/busy").await.unwrap()).await.len(), 5203);
    // It left the log, so nothing of that was read at all.
    assert!(quiet <= 2, "{quiet} requests");
}

/// Storage takes requests and doesn't answer, for a while or for long.
#[tokio::test(start_paused = true)]
async fn storage_that_does_not_answer_is_asked_again_and_a_client_is_told() {
    use std::sync::atomic::Ordering::Relaxed;
    let b = Bucket::new(19, Faults { latency: Duration::from_millis(25), ..Default::default() });
    let log = Log::start("n1", b.objects(), LogConfig::default()).await.unwrap();
    for id in [T, "sqlite/other"] {
        log.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (log.open(T).await.unwrap().tenant, log.open("sqlite/other").await.unwrap().tenant);
    let took = async |t: &Tenant| {
        let began = tokio::time::Instant::now();
        say(t, "x").await;
        began.elapsed()
    };
    // A commit into the manifest, and later one into the log, whose second copy gets no answer either.
    for _ in 0..2 {
        b.hangs.store(2, Relaxed);
        let first = took(&t).await;
        assert!(first < Duration::from_secs(8), "{first:?}");
        assert!(took(&other).await < Duration::from_millis(500));
        for t in [&t, &other] {
            say_abc(t).await;
        }
    }
    assert_eq!(log.waiting_for(), None);
    // Nothing gets through: the client hears after a minute that nobody knows, and so may an alarm.
    b.hangs.store(1_000_000, Relaxed);
    let (lsn, began) = (t.append(&[b"maybe"]).unwrap(), tokio::time::Instant::now());
    assert!(matches!(t.durable(lsn).await, Err(Error::Unknown(_))));
    assert!((60..62).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
    assert!(log.waiting_for().unwrap() > Duration::from_secs(55));
    // The log went on trying. All is stored soon after storage is back.
    let later = other.append(&[b"later"]).unwrap();
    tokio::time::sleep(Duration::from_secs(600)).await;
    b.hangs.store(0, Relaxed);
    let began = tokio::time::Instant::now();
    other.durable(later).await.unwrap();
    t.durable(lsn).await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(45), "{:?}", began.elapsed());
    assert_eq!(log.waiting_for(), None);
}

/// Its first frame's segment meets the fence of another tenant and goes up again; the second is stored
/// behind it, and is not acknowledged before the first. Opened again here, both are there.
#[tokio::test]
async fn a_frame_stored_behind_one_on_its_way_again_is_not_told_as_lost() {
    let b = Bucket::new(20, Faults::default());
    let first = b.another();
    let one = Log::start("n1", first.objects(), quick()).await.unwrap();
    let two = node("n2", &b).await;
    for id in [T, "sqlite/other"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, other) = (one.open(T).await.unwrap().tenant, one.open("sqlite/other").await.unwrap().tenant);
    for t in [&t, &other] {
        say_abc(t).await;
    }
    first.hold(Some("/0000000000000001.zst"));
    other.append(&[b"lost"]).unwrap();
    t.append(&[b"d"]).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let second = t.append(&[b"e"]).unwrap();
    while b.objects().list("dblog/seg/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    two.open("sqlite/other").await.unwrap();
    // The first goes up again as the third, and hangs there.
    first.hold(Some("/0000000000000003.zst"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let again = tokio::spawn({
        let one = one.clone();
        async move { one.open(T).await.unwrap() }
    });
    let told = t.durable(second).await;
    assert!(matches!(told, Err(Error::Unknown(_))), "{told:?}");
    first.hold(None);
    assert_eq!(texts(&mut again.await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

/// A fence in a quiet node's log is collected in time. If the node went on in that log it would store
/// frames under the fence's number, and a pass that repeats what the last one did would delete them.
#[tokio::test]
async fn a_number_of_a_log_is_never_used_twice() {
    let b = Bucket::new(21, Faults::default());
    let cfg = LogConfig { quarantine: Duration::from_secs(1), ..quick() };
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", b.objects(), cfg).await.unwrap();
    for id in [T, "sqlite/taken"] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
    }
    let (t, taken) = (one.open(T).await.unwrap().tenant, one.open("sqlite/taken").await.unwrap().tenant);
    // One that doesn't write to the log yet, and one that does and is taken over.
    for s in ["a", "b"] {
        say(&t, s).await;
    }
    say_abc(&taken).await;
    say(&taken, "d").await;
    let segments = async || b.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
    let before = segments().await;
    let new = two.open("sqlite/taken").await.unwrap().tenant;
    let fence = segments().await.into_iter().find(|k| !before.contains(k)).unwrap();
    say(&new, "e").await;
    new.close().await.unwrap();
    let gc = collector(&b, Duration::from_secs(1)).await;
    for i in 0.. {
        assert!(i < 60, "the fence stays");
        tokio::time::sleep(Duration::from_millis(100)).await;
        gc.collect_garbage().await.unwrap();
        if !b.objects().exists(&fence).await.unwrap() {
            break;
        }
    }
    for s in ["c", "d", "e"] {
        say(&t, s).await;
    }
    gc.collect_garbage().await.unwrap();
    assert_eq!(texts(&mut two.open(T).await.unwrap()).await, ["a", "b", "c", "d", "e"]);
}

/// It took a dead node's tenant and hangs before it looks into the log. Meanwhile another node has the
/// tenant, moves its frames to storage of its own, and the log is collected.
#[tokio::test]
async fn an_open_that_hangs_does_not_take_a_collected_log_for_an_empty_one() {
    let b = Bucket::new(22, Faults::default());
    let slow = b.another();
    let cfg = LogConfig { quarantine: Duration::ZERO, ..quick() };
    let (one, two) = (node("n1", &b).await, Log::start("n2", slow.objects(), cfg.clone()).await.unwrap());
    let three = Log::start("n3", b.objects(), cfg).await.unwrap();
    one.create(T, state(0, &[]), HOUR).await.unwrap();
    let t = one.open(T).await.unwrap().tenant;
    say_abc(&t).await;
    for s in ["d", "e"] {
        say(&t, s).await;
    }
    drop((t, one));
    slow.hold(Some("dblog/idx"));
    let hangs = tokio::spawn(async move { (two.open(T).await, two) });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let new = three.open(T).await.unwrap().tenant;
    say(&new, "f").await;
    new.close().await.unwrap();
    for _ in 0..4 {
        three.collect_garbage().await.unwrap();
    }
    assert_eq!(b.objects().list("dblog/seg/").await.unwrap(), []);
    slow.hold(None);
    // Somebody else took it since, and it says so. Opened again it has all.
    let (first, two) = hangs.await.unwrap();
    assert!(matches!(first, Err(Error::Fenced(_))), "{first:?}");
    let mut o = two.open(T).await.unwrap();
    assert_eq!(texts(&mut o).await, ["a", "b", "c", "d", "e", "f"]);
}

/// A state too big for the manifest lies in an object of the log's own when it becomes history, and only that
/// one names what it refers to. A branch from there shares it.
#[tokio::test]
async fn a_branch_of_an_old_big_state_has_what_that_refers_to() {
    let b = Bucket::new(31, Faults::default());
    let log = node("n1", &b).await;
    let old = format!("dblog/t/{T}/o/layer-1-00000000-0");
    b.objects().put(&old, bytes("old")).await.unwrap();
    let mut n = 1u64;
    let big: String = (0..20_000).map(|_| { n = n.wrapping_mul(6364136223846793005).wrapping_add(1); (b'a' + (n >> 33) as u8 % 26) as char }).collect();
    let first = State { state: serde_json::json!({ "big": big }), covered: 0, refs: vec![old.clone()] };
    log.create(T, first.clone(), HOUR).await.unwrap();
    let t = log.open(T).await.unwrap().tenant;
    say(&t, "a").await;
    t.advance(state(1, &[])).await.unwrap();
    let manifest = String::from_utf8(b.objects().get(&format!("dblog/t/{T}/manifest.json")).await.unwrap().unwrap().to_vec()).unwrap();
    assert!(manifest.contains(".base") && !manifest.contains(&old), "only the object names it");
    log.branch(T, "sqlite/then", At::Lsn(0), HOUR).await.unwrap();
    assert_eq!(log.open("sqlite/then").await.unwrap().state, first);
}

/// The old owner doesn't know that it is none any more, and has written to no log yet. It is the one that is
/// refused, whoever writes first.
#[tokio::test]
async fn an_open_that_claims_refuses_the_owner_before() {
    let b = Bucket::new(32, Faults::default());
    let (one, two) = (node("n1", &b).await, node("n2", &b).await);
    for (id, before) in [("sqlite/read", 0), ("sqlite/wrote", 1), ("sqlite/logs", 5)] {
        one.create(id, state(0, &[]), HOUR).await.unwrap();
        let old = one.open(id).await.unwrap().tenant;
        for i in 0..before {
            say(&old, &i.to_string()).await;
        }
        let new = two.open_claiming(id, true, |_| {}).await.unwrap().tenant;
        let lsn = old.append(&[b"late"]).unwrap();
        assert!(matches!(old.durable(lsn).await, Err(Error::Fenced(_))), "{id}");
        assert_eq!(say(&new, "new").await, before + 1, "{id}");
        new.close().await.unwrap();
        assert_eq!(texts(&mut one.open(id).await.unwrap()).await.len() as u64, before + 1, "{id}");
    }
}

/// Tenants commit all the time, for so long that their manifests are written anew: that takes all they have out of the log, for whoever
/// opens them next, and no commit waits for it. Once one is quiet, its manifest names no log any more.
#[tokio::test(start_paused = true)]
async fn a_manifest_is_written_anew_beside_commits() {
    let b = Bucket::new(33, Faults { latency: Duration::from_millis(25), ..Default::default() });
    let log = Log::start("n1", b.objects(), LogConfig::default()).await.unwrap();
    let mut open = Vec::new();
    for i in 0..5 {
        let id = format!("sqlite/{i}");
        log.create(&id, state(0, &[]), HOUR).await.unwrap();
        open.push(log.open(&id).await.unwrap().tenant);
    }
    let manifest = async || serde_json::from_slice::<serde_json::Value>(&b.objects().get("dblog/t/sqlite/0/manifest.json").await.unwrap().unwrap()).unwrap();
    let commits = async |t: &Tenant, every: u64, size: usize| {
        let (end, mut slowest) = (tokio::time::Instant::now() + Duration::from_secs(240), Duration::ZERO);
        while tokio::time::Instant::now() < end {
            let began = tokio::time::Instant::now();
            t.durable(t.append(&[&vec![7; size]]).unwrap()).await.unwrap();
            slowest = slowest.max(began.elapsed());
            tokio::time::sleep(Duration::from_millis(every)).await;
        }
        slowest
    };
    // The last one makes a segment every 50 ms. After 4,096 of them, manifests that name the log from before are written anew. The others'
    // frames are too large to be kept in memory till then: each is a request.
    let all = tokio::join!(commits(&open[0], 300, 70_000), commits(&open[1], 330, 70_000), commits(&open[2], 370, 70_000), commits(&open[3], 410, 70_000), commits(&open[4], 20, 10));
    assert!(all.0.max(all.1).max(all.2).max(all.3).max(all.4) < Duration::from_millis(150), "a commit waited: {all:?}");
    let m = manifest().await;
    assert!(m["run"]["after"].as_u64().unwrap() > 4000, "it names the log from later on: {}", m["run"]);
    assert!(m["pieces"].as_array().unwrap().len() < 100, "all before that is in objects of its own: {}", m["pieces"].as_array().unwrap().len());
    commits(&open[4], 20, 10).await;
    let m = manifest().await;
    assert!(m["run"].is_null(), "{}", m["run"]);
}

/// Databases that write alike don't come to the same bound at the same moment, and none goes over it.
#[test]
fn bounds_are_apart() {
    let of: Vec<u64> = (0..100).map(|i| apart(&format!("mysql/{i}"), 512)).collect();
    assert!(of.iter().all(|n| (384..=512).contains(n)));
    let most = of.iter().map(|n| of.iter().filter(|m| *m == n).count()).max().unwrap();
    assert!(most <= 6, "{most} of 100 at the same");
    assert_eq!((apart("mysql/1", 512), apart("mysql/1", 1), apart("mysql/1", u64::MAX) > u64::MAX / 2), (of[1], 1, true));
}
