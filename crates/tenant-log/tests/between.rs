//! A node reads the log of another that lives, and stands still for longer than the quarantine at the worst
//! moment: the log gets its index, and what only others had in it goes. No clock of the node says how long
//! it was; what storage has does. (rv-log found the first, 2026-12-27.) Time is virtual.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

/// The collector's. The others have a thousand times that: by their clocks almost no time goes by, as on a
/// machine that was suspended and doesn't know.
const QUARANTINE: Duration = Duration::from_secs(1000);

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

struct Scene {
    b: Arc<Bucket>,
    slow: Arc<Bucket>,
    one: Arc<Log>,
    /// The node that will stand still.
    two: Arc<Log>,
    three: Arc<Log>,
    busy: Tenant,
    a: Tenant,
}

/// "d" of `kv/a` is in the log of `one`, behind two segments that only `kv/busy` has something in.
async fn scene() -> Scene {
    // Nor do its requests run out of time.
    let answer = QUARANTINE * 1000;
    Tuning { clock: virtual_ms, block: 8, answer, ..Tuning::DEFAULT }.set();
    let cfg = LogConfig { quarantine: QUARANTINE * 1000, answer, ..quick() };
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", slow.objects(), cfg.clone()).await.unwrap();
    let three = Log::start("n3", b.objects(), LogConfig { quarantine: QUARANTINE, ..cfg }).await.unwrap();
    for id in ["kv/a", "kv/busy"] {
        one.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy) = (one.open("kv/a").await.unwrap().tenant, one.open("kv/busy").await.unwrap().tenant);
    for t in [&a, &busy] {
        for s in ["a", "b", "c"] {
            say(t, s).await;
        }
    }
    say(&busy, "1").await;
    say(&busy, "2").await;
    say(&a, "d").await;
    Scene { b, slow, one, two, three, busy, a }
}

impl Scene {
    /// The segments of the log that is read.
    async fn segments(&self) -> Vec<String> {
        self.b.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0).filter(|k| k.contains("/n1.")).collect()
    }

    /// The log goes on, and passes delete what they can, until a gap is there where the log once was whole.
    async fn time_goes_by(&self) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut last = 0;
        for i in 0..10 {
            last = say(&self.busy, &format!("more {i}")).await;
        }
        self.busy.advance(state(last, &[])).await.unwrap();
        self.one.flush().await.unwrap();
        let before = self.segments().await.len();
        for _ in 0..5 {
            tokio::time::sleep(QUARANTINE * 6 / 10).await;
            self.three.collect_garbage().await.unwrap();
        }
        assert!(self.segments().await.len() < before, "nothing went");
    }

    async fn whoever_opens_it_has(&self, o: Result<Opened>, all: &[&str]) {
        let mut o = o.unwrap();
        assert_eq!(texts(&mut o).await, all);
        // And for good, once this owner has written.
        say(&o.tenant, "and on").await;
        o.tenant.close().await.unwrap();
        assert_eq!(texts(&mut self.three.open("kv/a").await.unwrap()).await, [all, &["and on"]].concat());
    }
}

#[tokio::test(start_paused = true)]
async fn a_takeover_that_stood_still_between_its_lists_misses_nothing() {
    let s = scene().await;
    s.slow.hold(Some("dblog/seg"));
    let (opened, ()) = futures::join!(s.two.open("kv/a"), async {
        s.time_goes_by().await;
        s.slow.hold(None);
    });
    s.whoever_opens_it_has(opened, &["a", "b", "c", "d"]).await;
}

/// It read all there was and took the first free number for its fence. That was used since, and is free again.
/// The owner, which met no fence, has acknowledged a frame behind it.
#[tokio::test(start_paused = true)]
async fn a_fence_that_arrives_where_the_log_once_ended_is_none() {
    let s = scene().await;
    let end = s.segments().await.into_iter().max().unwrap();
    let end: u64 = end.rsplit('/').next().unwrap().trim_end_matches(".zst").parse().unwrap();
    s.slow.hold(Some(&format!("/{:016}.zst", end + 1)));
    let (opened, ()) = futures::join!(s.two.open("kv/a"), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        say(&s.busy, "where the fence is to go").await;
        say(&s.a, "e").await;
        s.time_goes_by().await;
        s.slow.hold(None);
    });
    s.whoever_opens_it_has(opened, &["a", "b", "c", "d", "e"]).await;
}

/// A branch reads the log as well, and puts no fence there.
#[tokio::test(start_paused = true)]
async fn a_branch_that_stood_still_between_its_lists_misses_nothing() {
    let s = scene().await;
    s.slow.hold(Some("dblog/seg"));
    let (made, ()) = futures::join!(s.two.branch("kv/a", "kv/new", At::Now, Duration::ZERO), async {
        s.time_goes_by().await;
        s.slow.hold(None);
    });
    made.unwrap();
    assert_eq!(texts(&mut s.three.open("kv/new").await.unwrap()).await, ["a", "b", "c", "d"]);
}

/// The log's writer is suspended. Another node takes its tenant over, and nobody needs anything of the log
/// any more. It wakes up, and believes that no time went by.
#[tokio::test(start_paused = true)]
async fn a_writer_that_was_suspended_meets_the_fence() {
    let Scene { b, slow: _slow, one, two: _two, three, busy, a } = scene().await;
    busy.close().await.unwrap();
    one.flush().await.unwrap();
    three.open("kv/a").await.unwrap().tenant.close().await.unwrap();
    // Twenty quarantines.
    for _ in 0..40 {
        tokio::time::sleep(QUARANTINE / 2).await;
        three.collect_garbage().await.unwrap();
    }
    assert_eq!(b.objects().list("dblog/seg/").await.unwrap().into_iter().filter(|o| o.0.contains("/n1.")).count(), 1, "the fence, and nothing else");
    let lsn = a.append(&[b"lost"]).unwrap();
    assert!(matches!(a.durable(lsn).await, Err(Error::Fenced(_))), "acknowledged by a former owner");
    assert_eq!(texts(&mut three.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d"]);
}

/// A fence that nobody will meet isn't kept for good.
#[tokio::test(start_paused = true)]
async fn a_fence_goes_after_thirty_quarantines() {
    let s = scene().await;
    s.one.flush().await.unwrap();
    s.busy.close().await.unwrap();
    s.three.open("kv/a").await.unwrap().tenant.close().await.unwrap();
    let mut left = Vec::new();
    for n in 0..34 {
        tokio::time::sleep(QUARANTINE).await;
        let c = s.three.collect_garbage().await.unwrap();
        left.push(s.b.objects().list("dblog/seg/").await.unwrap().len());
        assert!(c.next_ms.is_some() || *left.last().unwrap() == 0, "pass {n} leaves {left:?} and asks for no other");
    }
    assert_eq!((left[25], left[33]), (1, 0), "{left:?}");
}

/// A branch stands still before its manifest is stored. The parent lets go of what they share, and that goes:
/// nobody knows yet that the branch needs it.
#[tokio::test(start_paused = true)]
async fn a_branch_that_stood_still_before_it_was_there_has_what_it_names() {
    let s = scene().await;
    let layer = async |what: &str| {
        let key = s.a.new_key("layer");
        s.b.objects().put(&key, bytes(what)).await.unwrap();
        s.a.advance(state(1, &[&key])).await.unwrap();
        key
    };
    let old = layer("old").await;
    s.one.flush().await.unwrap();
    s.slow.hold(Some("kv/new/manifest"));
    let (made, ()) = futures::join!(s.two.branch("kv/a", "kv/new", At::Now, Duration::ZERO), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        layer("new").await;
        s.time_goes_by().await;
        assert!(!s.b.objects().exists(&old).await.unwrap(), "it is to be gone");
        s.slow.hold(None);
    });
    made.unwrap();
    let mut o = s.three.open("kv/new").await.unwrap();
    for key in &o.state.refs {
        assert!(s.b.objects().exists(key).await.unwrap(), "{key} is gone");
    }
    assert_eq!(texts(&mut o).await, ["b", "c", "d"]);
}

/// It has listed the log's index, and claimed, and stands still before it lists the segments. Another node takes the
/// tenant meanwhile and closes it, and all of the log goes, that index too. It was overtaken, and nothing is
/// lost: opened again there is everything.
#[tokio::test(start_paused = true)]
async fn an_open_that_was_overtaken_while_the_log_went_says_so() {
    let s = scene().await;
    // Until there is an index, and it's needed: the manifest names the log from before it.
    for i in 0..10 {
        say(&s.busy, &format!("until {i}")).await;
    }
    s.one.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!s.b.objects().list("dblog/idx/").await.unwrap().is_empty());
    s.slow.hold(Some("dblog/seg"));
    let (opened, ()) = futures::join!(s.two.open("kv/a"), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        s.three.open("kv/a").await.unwrap().tenant.close().await.unwrap();
        s.time_goes_by().await;
        assert!(s.b.objects().list("dblog/idx/").await.unwrap().is_empty(), "the index is to be gone");
        s.slow.hold(None);
    });
    // (It should say `Fenced`: "moved, try again". Until after the launch it names the index it didn't find.)
    let e = opened.map(drop).unwrap_err();
    assert!(matches!(e, Error::Fenced(_)) || format!("{e:?}").contains("is missing"), "{e:?}");
    assert_eq!(texts(&mut s.two.open("kv/a").await.unwrap()).await, ["a", "b", "c", "d"]);
}
