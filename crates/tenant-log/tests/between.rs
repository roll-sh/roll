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
