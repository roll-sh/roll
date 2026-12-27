//! What a review found (rv-log, 2026-12-26), one test for each.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// "e" is stored, behind "d", whose segment met another tenant's fence and is on its way again. The
/// tenant is opened again here: "d" is told as unknown, "e" as not stored. The new handle has both.
#[tokio::test]
async fn a_frame_stored_behind_one_on_its_way_again_is_not_told_as_refused() {
    let b = Bucket::new(1, Faults::default());
    let first = b.another();
    let one = Log::start("n1", first.objects(), quick()).await.unwrap();
    let two = Log::start("n2", b.objects(), quick()).await.unwrap();
    let mut open = Vec::new();
    for id in ["kv/lost", "kv/t"] {
        one.create(id, state(0, &[]), LONG).await.unwrap();
        open.push(one.open(id).await.unwrap().tenant);
        for s in ["a", "b", "c"] {
            say(open.last().unwrap(), s).await;
        }
    }
    let (t, lost) = (open.pop().unwrap(), open.pop().unwrap());
    first.hold(Some("/0000000000000001.zst"));
    lost.append(&[b"lost"]).unwrap();
    let d = t.append(&[b"d"]).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let e = t.append(&[b"e"]).unwrap();
    while b.objects().list("dblog/seg/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The fence gets the first segment's number; what was meant for it goes up again as the third.
    two.open("kv/lost").await.unwrap();
    first.hold(Some("/0000000000000003.zst"));
    lost.fenced().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = tokio::spawn({
        let one = one.clone();
        async move { texts(&mut one.open("kv/t").await.unwrap()).await }
    });
    let (of_d, of_e) = (t.durable(d).await, t.durable(e).await);
    first.hold(None);
    let has = again.await.unwrap();
    println!("d: {of_d:?}, e: {of_e:?}, and the next handle has {has:?}");
    assert!(!(matches!(of_e, Err(Error::Fenced(_))) && has.iter().any(|f| f == "e")), "\"e\" is stored, and told as {of_e:?}");
}

/// A list of the log's own that a manifest names is gone. No pass gets through any more, and none
/// says so: nobody is told (docs/databases/garbage.md, "How you hear of it").
#[tokio::test]
async fn a_pass_that_can_never_end_says_that_it_stopped() {
    let b = Bucket::new(2, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    // Too large for the manifest once it's history.
    let noise: Vec<u64> = (0..2000).map(|_| rand::random()).collect();
    t.advance_kept(State { state: serde_json::json!(noise), covered: 1, refs: Vec::new() }).await.unwrap();
    for covered in 2..=4 {
        say(&t, "x").await;
        let key = t.new_key("layer");
        log.objects().put(&key, bytes("x")).await.unwrap();
        t.advance(state(covered, &[&key])).await.unwrap();
    }
    log.flush().await.unwrap();
    let own = log.objects().list("dblog/t/kv/a/h/").await.unwrap();
    let base = own.iter().find(|o| o.0.ends_with(".base")).expect("a state kept as history").0.clone();
    log.objects().delete(&base).await.unwrap();
    let mut ends = Vec::new();
    for _ in 0..3 {
        ends.push(log.collect_garbage().await);
    }
    assert!(ends.iter().all(|e| matches!(e, Ok(c) if c.held.iter().any(|h| h.contains(&base)))), "{ends:?}");
}

/// A segment that lands after a pass read its block's index (its upload was given up, and arrives after
/// all) is never taken as read. Its index goes, it stays, and from then on every pass stops.
#[tokio::test]
async fn a_segment_that_lands_late_does_not_stop_the_collection() {
    let b = Bucket::new(3, Faults::default());
    let node = |quarantine| Log::start("n", b.objects(), LogConfig { quarantine, ..quick() });
    let log = node(LONG).await.unwrap();
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    for i in 0..300 {
        say(&t, &i.to_string()).await;
    }
    // It goes on in the log from the second block on, with a frame on its way: the first isn't needed, the
    // index of the second is.
    let last = t.append(&[b"on its way"]).unwrap();
    t.advance(state(300, &[])).await.unwrap();
    t.durable(last).await.unwrap();
    for i in 0..300 {
        say(&t, &format!("after {i}")).await;
    }
    while b.objects().list("dblog/idx/").await.unwrap().len() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let late = b.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0).min().unwrap();
    let raw = b.objects().get(&late).await.unwrap().unwrap();
    b.objects().delete(&late).await.unwrap();
    log.collect_garbage().await.unwrap();
    b.objects().put(&late, raw).await.unwrap();
    let later = node(Duration::ZERO).await.unwrap();
    for pass in 1..=5 {
        assert_eq!(later.collect_garbage().await.unwrap().held, Vec::<String>::new(), "pass {pass}");
    }
    assert!(!b.objects().exists(&late).await.unwrap());
}

/// An open hangs while it lists the dead owner's log. Meanwhile another node takes the tenant, closes
/// it, and the log goes. The open then finds an empty log, and answers without what was acknowledged.
#[tokio::test]
async fn an_open_that_hung_while_the_log_went_does_not_miss_frames() {
    let b = Bucket::new(4, Faults::default());
    let slow = b.another();
    let cfg = LogConfig { quarantine: Duration::from_millis(400), ..quick() };
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", slow.objects(), cfg.clone()).await.unwrap();
    let three = Log::start("n3", b.objects(), cfg).await.unwrap();
    one.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = one.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c", "d"] {
        say(&t, s).await;
    }
    drop((t, one));
    slow.hold(Some("dblog/idx"));
    let hung = tokio::spawn(async move { two.open("kv/a").await.map(|o| (o, two)) });
    tokio::time::sleep(Duration::from_millis(50)).await;
    three.open("kv/a").await.unwrap().tenant.close().await.unwrap();
    // A fence is gone after thirty of its quarantines.
    let gc = Log::start("gc", b.objects(), LogConfig { quarantine: Duration::from_millis(20), ..quick() }).await.unwrap();
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        gc.collect_garbage().await.unwrap();
    }
    assert_eq!(b.objects().list("dblog/seg/").await.unwrap(), []);
    slow.hold(None);
    let Ok((mut o, _two)) = hung.await.unwrap() else { return };
    assert_eq!(texts(&mut o).await, ["a", "b", "c", "d"]);
}

/// docs/databases/garbage.md: what the collector deleted by mistake is put back from the bucket's
/// versions. But the book still has it among the doomed, and the next pass deletes those before it looks.
#[tokio::test]
async fn an_object_that_was_put_back_stays() {
    let b = Bucket::new(5, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    let key = t.new_key("layer");
    log.objects().put(&key, bytes("x")).await.unwrap();
    t.advance(state(1, &[&key])).await.unwrap();
    say(&t, "2").await;
    t.advance(state(2, &[])).await.unwrap();
    log.flush().await.unwrap();
    log.collect_garbage().await.unwrap();
    assert!(!log.objects().exists(&key).await.unwrap());
    // As after a mistake: a manifest names it all the same, and somebody puts it back.
    say(&t, "3").await;
    t.advance(state(3, &[&key])).await.unwrap();
    log.objects().put(&key, bytes("x")).await.unwrap();
    let pass = log.collect_garbage().await;
    assert!(log.objects().exists(&key).await.unwrap(), "put back, named by a manifest, and deleted again; the pass said {pass:?}");
}

/// The create of a branch gets no answer for long and is given up, and the branch deleted. Then the create
/// arrives. It makes no database that nobody knows of, and what stood in its way goes too.
#[tokio::test(start_paused = true)]
async fn a_branch_whose_create_lands_after_it_was_given_up_is_not_left_behind() {
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let cfg = || LogConfig { quarantine: Duration::ZERO, ..quick() };
    let log = Log::start("n", slow.late(), cfg()).await.unwrap();
    let other = Log::start("m", b.objects(), cfg()).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    slow.hold(Some("kv/b/manifest"));
    assert!(matches!(log.branch("kv/a", "kv/b", At::Now, LONG).await, Err(Error::Storage(_))));
    other.delete("kv/b").await.unwrap();
    slow.hold(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(matches!(other.open("kv/b").await, Err(Error::NotFound(_))), "a database nobody knows of");
    other.delete("kv/b").await.unwrap();
    // Nor does the parent wait for a branch that never was.
    other.delete("kv/a").await.unwrap();
    for _ in 0..6 {
        other.collect_garbage().await.unwrap();
        // The next millisecond, by the wall clock.
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(b.objects().list("dblog/t/").await.unwrap(), []);
}
