//! How fast a vhost's messages may move by themselves.
//!
//! A dead letter, a message whose time ran out, one that falls due: nobody waits for an answer, so
//! nothing slows them down. RabbitMQ lets such a message go round for as long as its queues send
//! it, and programs rely on that to try again later. Here they have a pace: each copy that's about
//! to be made counts, before it's made, and over the pace the message stays where it is until its
//! turn comes. None is dropped for it.
//!
//! A message's first step counts a tenth of the later ones: it can only happen once for each
//! message somebody published, so a queue that runs out all at once isn't held up for long.

use crate::queue::QueueShared;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// What each vhost may do by itself, on each node.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Copies a second, of messages that haven't moved before.
    pub copies: u64,
    /// Bytes a second, of all copies.
    pub bytes: u64,
    /// While the vhost holds so many messages, or so many bytes of them, one that has moved before
    /// goes to several queues only within `beyond` ([`Pace::beyond`]).
    pub room: u64,
    pub room_bytes: u64,
    /// So many more messages it may make by itself then than leave it for good, of [`EACH`] bytes on
    /// average, and after that one every `even_so`.
    pub beyond: u64,
    pub even_so: Duration,
}

/// Bytes a message may have on average, beyond the room.
const EACH: u64 = 4 << 10;

impl Default for Limits {
    fn default() -> Self {
        Limits { copies: 20_000, bytes: 16 << 20, room: 250_000, room_bytes: 256 << 20, beyond: 1000, even_so: Duration::from_secs(60) }
    }
}

/// How many copies of a new message one of a message that has moved before counts for.
pub const AGAIN: u64 = 10;

/// Seconds' worth that may go at once after a while without any.
const DEPTH: f64 = 5.0;

/// The most it can owe, in seconds.
const MOST_OWED: f64 = 60.0;

/// A wait is a little longer than it has to be, so several go when it's over.
const AT_LEAST: Duration = Duration::from_millis(50);

/// How often to look whether there's room again.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// A queue's letters wait for the vhost's pace ([`QueueShared::waits`]).
pub const PACE: u64 = 1;
/// They wait until the vhost holds less, or somebody takes messages out where they go.
pub const ROOM: u64 = 2;
/// More of them wait than the queue itself may hold: whoever publishes to it waits too.
pub const OVER_LENGTH: u64 = 4;

/// Why a message can't move yet, and how long to wait before asking again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hold {
    pub why: u64,
    pub wait: Duration,
}

pub struct Pace {
    limits: Limits,
    /// The vhost's publish limits, if it has any (0: none): it does no more by itself.
    publish: AtomicU64,
    publish_bytes: AtomicU64,
    owed: Mutex<Owed>,
    beyond: Mutex<Beyond>,
    waiting: AtomicUsize,
    waiting_for_room: AtomicUsize,
}

/// A queue's own count since it started: messages and bytes that left it, and those that came of its
/// dead letters elsewhere ([`QueueShared::gone`], [`QueueShared::made`]).
pub(crate) type Counts = [u64; 4];

/// What a vhost without room made by itself, less what left it for good meanwhile.
#[derive(Default)]
struct Beyond {
    /// What each queue had counted at the last look. None: there was room until now.
    seen: Option<HashMap<String, Counts>>,
    msgs: i64,
    bytes: i64,
    /// Copies on their way: no queue has counted them yet.
    out: i64,
    out_bytes: i64,
    /// What's left until the next look.
    left: i64,
    left_bytes: i64,
    looked: Option<Instant>,
    /// When the last one went.
    last: Option<Instant>,
}

impl Beyond {
    /// `limit`: so many more messages may come of a queue's first letters. With those they were
    /// themselves, it has made twice that at most.
    fn look(&mut self, now: Vec<(String, Counts)>, limit: u64) {
        if let Some(seen) = &self.seen {
            for (queue, now) in &now {
                // From now on, for one that's new here or has started again, or whose numbers hadn't
                // come from its server yet.
                let Some(was) = seen.get(queue) else { continue };
                if was.iter().zip(now).any(|(was, now)| now < was) || (*was == Counts::default() && now[2] > limit.saturating_mul(2)) {
                    continue;
                }
                let more = |i: usize| (now[i] - was[i]) as i64;
                self.msgs += more(2) - more(0);
                self.bytes += more(3) - more(1);
            }
            self.msgs = self.msgs.max(0);
            self.bytes = self.bytes.max(0);
        }
        self.seen = Some(now.into_iter().collect());
        self.looked = Some(Instant::now());
    }
}

/// How a message goes to several queues though the vhost holds a lot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Goes {
    /// There's room, or it's its first step.
    #[default]
    Freely,
    /// Its copies count, until as many have left.
    Counted,
    /// The one that goes every `even_so`: it counts as one for one, so nothing is used up by it.
    EvenSo,
}

/// What's left to use, less what was used already.
#[derive(Default)]
struct Owed {
    at: Option<Instant>,
    copies: f64,
    bytes: f64,
    /// When somebody last looked, and how many messages and bytes there's room for since.
    room: Option<(Instant, i64, i64)>,
}

impl Default for Pace {
    fn default() -> Self {
        Pace::new(Limits::default())
    }
}

impl Pace {
    pub fn new(limits: Limits) -> Self {
        Pace { limits, publish: AtomicU64::new(0), publish_bytes: AtomicU64::new(0), owed: Mutex::default(), beyond: Mutex::default(), waiting: AtomicUsize::new(0), waiting_for_room: AtomicUsize::new(0) }
    }

    pub(crate) fn publish_limits(&self, msgs: u64, bytes: u64) {
        self.publish.store(msgs, Ordering::Relaxed);
        self.publish_bytes.store(bytes, Ordering::Relaxed);
    }

    fn rates(&self) -> (f64, f64) {
        let least = |limit: u64, publish: u64| (if publish == 0 { limit } else { limit.min(publish) }).max(1) as f64;
        (least(self.limits.copies, self.publish.load(Ordering::Relaxed).saturating_mul(AGAIN)), least(self.limits.bytes, self.publish_bytes.load(Ordering::Relaxed)))
    }

    /// Bring what's left up to now, and say how many seconds have to pass before the next may go.
    fn now_owed(&self, o: &mut Owed) -> f64 {
        let (copies, bytes) = self.rates();
        let now = Instant::now();
        let dt = o.at.map_or(DEPTH, |t| now.duration_since(t).as_secs_f64());
        o.at = Some(now);
        o.copies = (o.copies + dt * copies).min(DEPTH * copies);
        o.bytes = (o.bytes + dt * bytes).min(DEPTH * bytes);
        (-o.copies / copies).max(-o.bytes / bytes)
    }

    fn wait_for(&self, owed: f64) -> Option<Duration> {
        // The more wait, the less often each of them asks.
        let turn = Duration::from_millis(self.waiting.load(Ordering::Relaxed) as u64 / 2);
        (owed > 0.0).then(|| Duration::from_secs_f64(owed) + AT_LEAST + turn)
    }

    /// `more`: so many more messages the vhost holds then.
    fn spend(&self, o: &mut Owed, copies: usize, more: usize, size: usize, again: bool) {
        let (rate, bytes) = self.rates();
        o.copies = (o.copies - (copies as u64 * if again { AGAIN } else { 1 }) as f64).max(-MOST_OWED * rate);
        o.bytes = (o.bytes - copies as f64 * size as f64).max(-MOST_OWED * bytes);
        if let Some((_, msgs, bytes)) = &mut o.room {
            *msgs = msgs.saturating_sub(more as i64);
            *bytes = bytes.saturating_sub(more.saturating_mul(size) as i64);
        }
    }

    /// How long until the next may go. None: now.
    pub(crate) fn wait(&self) -> Option<Duration> {
        let owed = self.now_owed(&mut self.owed.lock());
        self.wait_for(owed)
    }

    /// Count the copies about to be made, or say how long to wait before asking again. They may be
    /// more than was left: what comes next waits for it. `more`: so many more messages the vhost
    /// holds then. `room` is asked last, when they'd go.
    pub(crate) fn take(&self, copies: usize, more: usize, size: usize, again: bool, room: impl FnOnce() -> bool) -> Option<Hold> {
        let mut o = self.owed.lock();
        let owed = self.now_owed(&mut o);
        if let Some(wait) = self.wait_for(owed) {
            return Some(Hold { why: PACE, wait });
        }
        if !room() {
            return Some(Hold { why: ROOM, wait: LOOK_AGAIN });
        }
        self.spend(&mut o, copies, more, size, again);
        None
    }

    /// Count copies that don't wait.
    pub(crate) fn count(&self, copies: usize, more: usize, size: usize, again: bool) {
        let mut o = self.owed.lock();
        self.now_owed(&mut o);
        self.spend(&mut o, copies, more, size, again);
    }

    /// Whether the vhost holds little enough for one message to become several. `held` says how
    /// many it holds, and their bytes; it's asked once a second at most.
    pub(crate) fn has_room(&self, held: impl FnOnce() -> (u64, u64)) -> bool {
        if let Some((at, msgs, bytes)) = self.owed.lock().room
            && at.elapsed() < LOOK_AGAIN
        {
            return msgs > 0 && bytes > 0;
        }
        let (msgs, bytes) = held();
        let left = |limit: u64, n: u64| limit.min(i64::MAX as u64) as i64 - n.min(i64::MAX as u64) as i64;
        let (msgs, bytes) = (left(self.limits.room, msgs), left(self.limits.room_bytes, bytes));
        self.owed.lock().room = Some((Instant::now(), msgs, bytes));
        msgs > 0 && bytes > 0
    }

    /// Without room: whether a message of this size may become `more` messages than it is, all the
    /// same. None: it waits. A vhost without room may make `beyond` more by itself than leave its
    /// queues: read, purged, dropped, passed on. Each queue counts both once, whatever server asks
    /// (`counts`), so what only goes round stops growing, and as long as anybody reads anything, or a
    /// queue drops what it can't hold, messages go on. Once it's used up one goes every `even_so`:
    /// nothing stands still for good.
    pub(crate) fn beyond(&self, more: usize, size: usize, counts: impl FnOnce() -> Vec<(String, Counts)>) -> Option<Goes> {
        let mut b = self.beyond.lock();
        if b.seen.is_none() || b.looked.is_none_or(|t| t.elapsed() >= LOOK_AGAIN) {
            b.look(counts(), self.limits.beyond);
            let limit = |n: u64| n.min(i64::MAX as u64) as i64;
            b.left = limit(self.limits.beyond) - b.msgs - b.out;
            b.left_bytes = limit(self.limits.beyond.saturating_mul(EACH)) - b.bytes - b.out_bytes;
        }
        let goes = if b.left > 0 && b.left_bytes > 0 {
            let bytes = more.saturating_mul(size) as i64;
            b.left -= more as i64;
            b.left_bytes = b.left_bytes.saturating_sub(bytes);
            b.out += more as i64;
            b.out_bytes = b.out_bytes.saturating_add(bytes);
            Goes::Counted
        } else if b.last.is_none_or(|t| t.elapsed() >= self.limits.even_so) {
            Goes::EvenSo
        } else {
            return None;
        };
        b.last = Some(Instant::now());
        Some(goes)
    }

    /// One that went [`Goes::Counted`] has its answer: its queue counts what it made.
    pub(crate) fn answered(&self, more: usize, size: usize) {
        let mut b = self.beyond.lock();
        b.out -= more as i64;
        b.out_bytes = b.out_bytes.saturating_sub(more.saturating_mul(size) as i64);
    }

    /// There's room again.
    pub(crate) fn within(&self) {
        let mut b = self.beyond.lock();
        if b.seen.is_some() {
            *b = Beyond { out: b.out, out_bytes: b.out_bytes, ..Beyond::default() };
        }
    }

    /// Whether some wait right now, and for what ([`PACE`], [`ROOM`]).
    pub fn why(&self) -> u64 {
        let some = |n: &AtomicUsize, why| if n.load(Ordering::Relaxed) > 0 { why } else { 0 };
        some(&self.waiting, PACE) | some(&self.waiting_for_room, ROOM)
    }

    /// One waits, until that's dropped.
    pub(crate) fn waits(&self, why: u64) -> Waits<'_> {
        let n = if why == ROOM { &self.waiting_for_room } else { &self.waiting };
        n.fetch_add(1, Ordering::Relaxed);
        Waits(n)
    }
}

pub(crate) struct Waits<'a>(&'a AtomicUsize);

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Why this queue's letters wait, as the API says it.
pub fn reason(q: &QueueShared) -> Option<&'static str> {
    let why = q.waits.load(Ordering::Relaxed);
    if why & ROOM != 0 {
        Some("room")
    } else if why & PACE != 0 {
        Some("pace")
    } else if q.stuck.load(Ordering::Relaxed) > 0 {
        Some("not_taken")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::Dest;
    use crate::log::{FileStore, LogStore, MemStore};
    use crate::message::{Message, Properties};
    use crate::meta::{MemMeta, MetaStore, SqliteMeta};
    use crate::queue::{Outcome, PublishResult, QueueRef};
    use crate::value::{FieldTable, FieldValue};
    use crate::vhost::{DeclareQueue, VHost};
    use crate::{Broker, BrokerConfig};
    use bytes::Bytes;
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Dir(std::env::temp_dir().join(format!("mq-pace-test-{}", crate::rand_u64())))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn start(own: Limits, meta: Arc<dyn MetaStore>, logs: Arc<dyn LogStore>) -> (Arc<Broker>, Arc<VHost>) {
        let b = Broker::start(BrokerConfig { vhost_own: own, ..BrokerConfig::default() }, meta, logs).await.unwrap();
        let vh = b.vhost("/").unwrap();
        (b, vh)
    }

    /// A queue whose dead letters go to `next` (an exchange, a routing key).
    async fn declare(vh: &VHost, name: &str, next: Option<(&str, &str)>, args: &[(&str, FieldValue)]) -> QueueRef {
        let mut args: FieldTable = args.iter().cloned().collect();
        if let Some((exchange, key)) = next {
            args.insert("x-dead-letter-exchange", exchange);
            args.insert("x-dead-letter-routing-key", key);
        }
        let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
        vh.declare_queue(d).await.unwrap().queue
    }

    fn message(body: String) -> Arc<Message> {
        Arc::new(Message::new("", "jobs", Properties { delivery_mode: Some(2), ..Default::default() }, Bytes::from(body)))
    }

    /// Put `n` messages in and have a consumer reject them all.
    async fn reject(q: &QueueRef, n: usize) {
        for i in 0..n {
            q.publish_wait(message(i.to_string()), None).await.unwrap();
        }
        let mut seqs = Vec::new();
        for _ in 0..n {
            seqs.push(q.get(1, false).await.unwrap().expect("a message").seq);
        }
        q.settle(1, seqs, Outcome::Reject).await;
    }

    async fn bodies(q: &QueueRef) -> Vec<Bytes> {
        q.peek(0, 10_000).await.unwrap().into_iter().map(|p| p.msg.body.clone()).collect()
    }

    fn waits(q: &QueueRef) -> u64 {
        q.shared.waits.load(Ordering::Relaxed)
    }

    fn ready(q: &QueueRef) -> u64 {
        q.shared.ready.load(Ordering::Relaxed)
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn copies_count_before_they_are_made() {
        let p = Pace::new(Limits { copies: 100, bytes: 1 << 20, ..Limits::default() });
        // Five seconds' worth, and one that takes more than what's left.
        assert!(p.take(499, 0, 1, false, || true).is_none() && p.take(3, 0, 1, true, || true).is_none());
        let hold = p.take(1, 0, 1, false, || true).expect("it waits");
        assert_eq!(hold.why, PACE);
        assert!((250..400).contains(&hold.wait.as_millis()), "{hold:?}");

        let p = Pace::new(Limits { copies: 1 << 40, bytes: 1000, ..Limits::default() });
        assert!(p.take(6, 0, 1000, false, || true).is_none() && p.take(1, 0, 1, false, || true).is_some());

        // What it may publish is also the most that goes round in it.
        let p = Pace::new(Limits::default());
        p.publish_limits(2, 0);
        assert!(p.take(11, 0, 1, true, || true).is_none() && p.take(1, 0, 1, true, || true).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn messages_that_go_round_wait_their_turn_and_all_come_back() {
        let (b, vh) = start(Limits { copies: 150, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let jobs = declare(&vh, "jobs", Some(("", "later")), &[]).await;
        let later = declare(&vh, "later", Some(("", "jobs")), &[("x-message-ttl", FieldValue::I64(1))]).await;
        let began = Instant::now();
        reject(&jobs, 100).await;
        until("its queue says why they wait", || waits(&later) == PACE).await;
        assert_eq!(reason(&later.shared), Some("pace"));
        until("all are back", || ready(&jobs) == 100).await;
        // 1,100 to count, 750 of them at once.
        assert!(began.elapsed() > Duration::from_millis(1500), "{:?}", began.elapsed());
        assert_eq!(bodies(&jobs).await.into_iter().collect::<BTreeSet<_>>().len(), 100);
        assert_eq!(b.dead_letters_dropped.load(Ordering::Relaxed), 0);
        until("nothing waits any more", || waits(&later) == 0 && later.shared.leaving.load(Ordering::Relaxed) == 0).await;
    }

    /// `jobs`, whose rejected messages wait in `later` and then go to both `one` and `two`, beside
    /// 20 old ones in `kept`.
    async fn retry_to_two(vh: &VHost) -> [QueueRef; 5] {
        vh.declare_exchange("both", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let (one, two, kept) = (declare(vh, "one", None, &[]).await, declare(vh, "two", None, &[]).await, declare(vh, "kept", None, &[]).await);
        for q in ["one", "two"] {
            vh.bind("both", Dest::queue(q), "", FieldTable::new(), None).await.unwrap();
        }
        let jobs = declare(vh, "jobs", Some(("", "later")), &[]).await;
        let later = declare(vh, "later", Some(("both", "")), &[("x-message-ttl", FieldValue::I64(1))]).await;
        for i in 0..20 {
            kept.publish_wait(message(format!("old {i}")), None).await.unwrap();
        }
        until("they're counted", || ready(&kept) == 20).await;
        [jobs, later, one, two, kept]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_vhost_that_holds_a_lot_makes_no_more_of_it_by_itself() {
        let (_b, vh) = start(Limits { room: 20, beyond: 1, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let [jobs, later, one, two, _kept] = retry_to_two(&vh).await;
        reject(&jobs, 3).await;
        until("one has gone and the others wait for room", || waits(&later) == ROOM && ready(&two) == 1).await;
        assert_eq!((reason(&later.shared), ready(&one)), (Some("room"), 1));
        assert!(vh.can_sleep(), "nothing happens until somebody takes messages out");
        one.purge().await.unwrap();
        until("the next has come", || (ready(&one), ready(&two)) == (1, 2)).await;
        two.purge().await.unwrap();
        until("all have come", || (ready(&one), ready(&two)) == (2, 1)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn messages_that_wait_for_room_go_as_somebody_takes_them() {
        let (b, vh) = start(Limits { room: 20, beyond: 5, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let [jobs, _later, one, two, _kept] = retry_to_two(&vh).await;
        reject(&jobs, 30).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut taken = BTreeSet::new();
        // Everything that fills the vhost waits, and there's always one to take out.
        while taken.len() < 60 {
            assert!(Instant::now() < deadline, "{} of 60", taken.len());
            for (i, q) in [&one, &two].into_iter().enumerate() {
                while let Some(d) = q.get(1, false).await.unwrap() {
                    assert!(taken.insert((i, d.msg.body.clone())), "twice");
                    q.settle(1, vec![d.seq], Outcome::Ack).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(b.dead_letters_dropped.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn messages_that_wait_for_room_never_stand_still() {
        let (_b, vh) = start(Limits { room: 20, beyond: 1, even_so: Duration::from_millis(200), ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let [jobs, _later, one, two, _kept] = retry_to_two(&vh).await;
        reject(&jobs, 4).await;
        until("all have come, though nobody takes any", || (ready(&one), ready(&two)) == (4, 4)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn messages_that_only_go_round_hardly_get_more_without_room() {
        let (_b, vh) = start(Limits { room: 20, beyond: 5, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let at_once = [("x-message-ttl", FieldValue::I64(1))];
        vh.declare_exchange("both", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        // Two queues that are always as good as empty.
        for q in ["one", "two"] {
            declare(&vh, q, Some(("", "again")), &at_once).await;
            vh.bind("both", Dest::queue(q), "", FieldTable::new(), None).await.unwrap();
        }
        // And one that drops what's too much, which makes room for others only once.
        declare(&vh, "log", None, &[("x-max-length", FieldValue::I64(2))]).await;
        vh.bind("both", Dest::queue("log"), "", FieldTable::new(), None).await.unwrap();
        let again = declare(&vh, "again", Some(("both", "")), &at_once).await;
        let jobs = declare(&vh, "jobs", Some(("both", "")), &[]).await;
        reject(&jobs, 1).await;
        until("they wait for room", || waits(&again) & ROOM != 0).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let (n, _) = vh.holds_now();
        assert!((15..80).contains(&n), "{n}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_that_takes_a_copy_needs_no_room() {
        let (_b, vh) = start(Limits { room: 20, beyond: 1, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let [jobs, _later, one, two, _kept] = retry_to_two(&vh).await;
        vh.unbind("both", Dest::queue("two"), "", FieldTable::new(), None).await.unwrap();
        let news = declare(&vh, "news", None, &[("x-queue-type", FieldValue::str("stream".to_string()))]).await;
        vh.bind("both", Dest::queue("news"), "", FieldTable::new(), None).await.unwrap();
        reject(&jobs, 10).await;
        until("all have come, though nobody takes any", || ready(&one) == 10 && news.shared.published.load(Ordering::Relaxed) == 10).await;
        assert_eq!(ready(&two), 0);
    }

    /// Dice that fall the same way every time.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize % n
        }
    }

    #[derive(Default)]
    struct Holds {
        server: usize,
        messages: usize,
        /// It drops what's more.
        max: Option<usize>,
        to: Vec<usize>,
        counts: Counts,
    }

    /// Queues that send each other what they hold, or drop it, and nobody reads: whatever the
    /// routes, no more comes of it than each server may make by itself.
    #[test]
    fn whatever_the_routes_a_vhost_without_room_makes_only_so_much_by_itself() {
        const BEYOND: usize = 8;
        for seed in 0..300 {
            let mut dice = Dice(seed);
            let servers: Vec<Pace> = (0..1 + dice.below(3)).map(|_| Pace::new(Limits { beyond: BEYOND as u64, even_so: Duration::from_secs(3600), ..Limits::default() })).collect();
            let n = 2 + dice.below(5);
            let mut queues: Vec<Holds> = Vec::new();
            for _ in 0..n {
                let max = (dice.below(3) == 0).then(|| dice.below(5));
                let to = if dice.below(4) == 0 { BTreeSet::new() } else { (0..1 + dice.below(4)).map(|_| dice.below(n)).collect() };
                queues.push(Holds { server: dice.below(servers.len()), messages: dice.below(20), max, to: to.into_iter().collect(), counts: [0; 4] });
            }
            let began: usize = queues.iter().map(|q| q.messages).sum();
            for _ in 0..100 {
                servers.iter().for_each(|p| p.beyond.lock().looked = None);
                for q in 0..n {
                    let pace = &servers[queues[q].server];
                    for _ in 0..queues[q].messages.min(10) {
                        // One that drops what's more may have none left by now.
                        if queues[q].messages == 0 {
                            break;
                        }
                        let to = queues[q].to.clone();
                        let Some(more) = to.len().checked_sub(1) else { break };
                        let counts = || queues.iter().enumerate().map(|(i, q)| (i.to_string(), q.counts)).collect();
                        let Some(goes) = (if more == 0 { Some(Goes::Freely) } else { pace.beyond(more, 1, counts) }) else { break };
                        for t in &to {
                            queues[*t].messages += 1;
                        }
                        queues[q].messages -= 1;
                        queues[q].counts[0] += 1;
                        queues[q].counts[2] += if goes == Goes::EvenSo { 1 } else { to.len() as u64 };
                        if goes == Goes::Counted {
                            pace.answered(more, 1);
                        }
                        for t in &mut queues {
                            let over = t.max.map_or(0, |m| t.messages.saturating_sub(m));
                            t.messages -= over;
                            t.counts[0] += over as u64;
                        }
                    }
                }
                let holds: usize = queues.iter().map(|q| q.messages).sum();
                // The last one that goes may become up to three more, and one goes even so.
                assert!(holds <= began + servers.len() * (BEYOND + 6), "{holds} of {began}, dice {seed}");
            }
        }
    }

    #[test]
    fn a_queues_count_goes_on_where_it_was_seen_last() {
        let p = Pace::new(Limits { beyond: 10, even_so: Duration::from_secs(3600), ..Limits::default() });
        let look = |counts: &[(&str, Counts)]| {
            p.beyond.lock().looked = None;
            let went = p.beyond(1, 1, || counts.iter().map(|(q, c)| (q.to_string(), *c)).collect()) == Some(Goes::Counted);
            if went {
                p.answered(1, 1);
            }
            went
        };
        // Whatever they did before isn't this vhost's business now.
        assert!(look(&[("a", [5, 0, 5000, 0])]));
        assert!(look(&[("a", [5, 0, 5000, 0]), ("b", [0, 0, 7000, 0])]), "one that's new here");
        assert!(look(&[("a", [2, 0, 3000, 0]), ("b", [0, 0, 7000, 0])]), "one that has started again");
        assert!(!look(&[("a", [2, 0, 3012, 0]), ("b", [0, 0, 7000, 0])]), "it made twelve");
        assert!(look(&[("a", [2, 0, 3012, 0]), ("b", [3, 0, 7000, 0])]), "three have left");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn letters_that_wait_take_no_room_from_those_that_come_back() {
        let (_b, vh) = start(Limits { copies: 1, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let word = |s: &str| FieldValue::str(s.to_string());
        let full = [("x-max-length", FieldValue::I64(5)), ("x-overflow", word("reject-publish"))];
        let jobs = declare(&vh, "jobs", Some(("", "done")), &full).await;
        // Here they count towards the length, until each of them has arrived.
        let strict = [&full[..], &[("x-queue-type", word("quorum")), ("x-dead-letter-strategy", word("at-least-once"))]].concat();
        let strict = declare(&vh, "strict", Some(("", "done")), &strict).await;
        declare(&vh, "done", None, &[]).await;
        vh.pace.count(1000, 0, 1, false);
        reject(&strict, 5).await;
        until("they wait", || waits(&strict) == PACE).await;
        // Not "rejected": a letter that's refused is dropped, and this one is sent again.
        assert_eq!(strict.publish_wait(message("back".into()), None).await.unwrap(), PublishResult::Failed);
        reject(&jobs, 5).await;
        until("they wait", || waits(&jobs) == PACE).await;
        for i in 0..5 {
            assert_eq!(jobs.publish_wait(message(format!("back {i}")), None).await.unwrap(), PublishResult::Accepted);
        }
        assert_eq!(jobs.publish_wait(message("too many".into()), None).await.unwrap(), PublishResult::Rejected);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_messages_that_go_to_many_queues_fall_due_a_few_at_a_time() {
        let (_b, vh) = start(Limits { copies: 1000, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let kind: FieldTable = [("x-delayed-type", FieldValue::str("fanout".to_string()))].into_iter().collect();
        vh.declare_exchange("timed", "x-delayed-message", true, false, false, kind, false).await.unwrap();
        for i in 0..200 {
            let name = format!("q{i}");
            declare(&vh, &name, None, &[]).await;
            vh.bind("timed", Dest::queue(name), "", FieldTable::new(), None).await.unwrap();
        }
        let headers: FieldTable = [("x-delay", FieldValue::I64(500))].into_iter().collect();
        for _ in 0..100 {
            let m = Message::new("timed", "", Properties { headers: Some(headers.clone()), ..Default::default() }, Bytes::from_static(b"due"));
            vh.publish("timed", m, None).await.unwrap();
        }
        let copies = || vh.queues().iter().map(|q| q.shared.published.load(Ordering::Relaxed)).sum::<u64>();
        until("the first are there", || copies() > 0).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        // 5,000 at once and 1,000 a second, of 20,000.
        let n = copies();
        assert!(n < 12_000, "{n}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_server_that_stops_leaves_those_that_wait_in_their_queue() {
        let dir = Dir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let open = || (SqliteMeta::open(&dir.0.join("meta.db")).unwrap(), FileStore::new(dir.0.join("logs")));
        let (meta, logs) = open();
        let (b, vh) = start(Limits { copies: 1, ..Limits::default() }, meta, logs).await;
        let jobs = declare(&vh, "jobs", Some(("", "done")), &[]).await;
        let done = declare(&vh, "done", None, &[]).await;
        reject(&jobs, 20).await;
        until("some have left and the others wait", || ready(&done) >= 5 && waits(&jobs) == PACE).await;
        let began = Instant::now();
        b.stop().await;
        assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
        drop((jobs, done, vh, b));

        let (meta, logs) = open();
        let (_b, vh) = start(Limits::default(), meta, logs).await;
        let (jobs, done) = (vh.queue("jobs").unwrap(), vh.queue("done").unwrap());
        let mut all = [bodies(&jobs).await, bodies(&done).await].concat();
        all.sort();
        let mut sent: Vec<Bytes> = (0..20).map(|i| Bytes::from(i.to_string())).collect();
        sent.sort();
        assert_eq!(all, sent, "each of them once");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_letters_of_a_queue_that_is_deleted_still_arrive() {
        let (_b, vh) = start(Limits { copies: 4, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let jobs = declare(&vh, "jobs", Some(("", "done")), &[]).await;
        let done = declare(&vh, "done", None, &[]).await;
        reject(&jobs, 30).await;
        until("some have left and the others wait", || ready(&done) >= 20 && waits(&jobs) == PACE).await;
        vh.delete_queue("jobs", false, false, None).await.unwrap();
        until("all are there", || ready(&done) >= 30).await;
        assert_eq!(bodies(&done).await.into_iter().collect::<BTreeSet<_>>().len(), 30);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn who_publishes_waits_for_a_queue_with_more_letters_than_it_may_hold() {
        let (_b, vh) = start(Limits { copies: 1, ..Limits::default() }, MemMeta::new(), MemStore::new()).await;
        let jobs = declare(&vh, "jobs", Some(("", "done")), &[("x-max-length", FieldValue::I64(1))]).await;
        declare(&vh, "done", None, &[]).await;
        for i in 0..1100 {
            jobs.publish(message(i.to_string()), None).await.unwrap();
        }
        until("it has more than it may hold", || waits(&jobs) & OVER_LENGTH != 0).await;
        let soon = Duration::from_millis(500);
        assert!(tokio::time::timeout(soon, vh.publish_to_queue("jobs", message("one more".into()), None)).await.is_err());
        // Only there.
        tokio::time::timeout(soon, vh.publish_to_queue("done", message("another".into()), None)).await.expect("the vhost's other queues take messages").unwrap();
    }
}
