//! Dead letters on their way out of a queue.
//!
//! A dead-lettered message leaves its queue once the next one has it: until then it's in the
//! first queue's log. A queue that couldn't store it is asked again, less and less often.
//! With `x-dead-letter-strategy: at-least-once` a letter also stays when it leads nowhere or when
//! a full queue refuses it, and the log says that it's on its way out, so a restart doesn't hand
//! it to a consumer once more.

use super::engine::Entry;
use crate::deadletter::Reason;
use crate::message::MessageRef;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// How many are on their way or wait for another try, and how many bytes of them. The rest wait
/// for their turn, in the log as before.
pub(super) const OUT: usize = 1024;
pub(super) const OUT_BYTES: u64 = 64 << 20;

/// The longest a letter that couldn't leave waits for its next try. It starts at a second.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// After so many tries (about two minutes) a letter no longer keeps its vhost awake.
const STUCK: u32 = 8;

/// How long to wait after a try that came to nothing, the `tries`th.
pub(crate) fn wait_after(tries: u32) -> Duration {
    Duration::from_secs(1 << tries.saturating_sub(1).min(6)).min(LONGEST_WAIT)
}

/// How far a message came.
#[derive(Debug, Default)]
pub struct Arrived {
    /// Queues that have it now, earlier tries included.
    pub at: Vec<String>,
    /// Nothing is left to try.
    pub done: bool,
    /// Copies that arrived this time, and their bytes, where those count ([`crate::pace`]).
    pub made: u64,
    pub made_bytes: u64,
    /// Whether it counts as one that left its queue, once it's done.
    pub gone: bool,
}

/// Tells who sent a message how far it came. Dropped, the message came nowhere.
pub struct Tell {
    seq: u64,
    to: mpsc::UnboundedSender<(u64, Arrived)>,
    /// Set once the queue it's in is deleted.
    deleted: Option<Arc<AtomicBool>>,
    told: bool,
}

impl Tell {
    pub(crate) fn new(seq: u64, to: &mpsc::UnboundedSender<(u64, Arrived)>) -> Self {
        Tell { seq, to: to.clone(), deleted: None, told: false }
    }

    /// Whether the message has nowhere to stay: its queue was deleted.
    pub(crate) fn is_last(&self) -> bool {
        self.deleted.as_ref().is_some_and(|d| d.load(Ordering::Acquire))
    }

    /// Whether anybody still wants to know. Once a queue has stopped here, its letters are for
    /// whoever has it next.
    pub(crate) fn heard(&self) -> bool {
        !self.to.is_closed()
    }

    pub fn arrived(mut self, a: Arrived) {
        self.told = true;
        let _ = self.to.send((self.seq, a));
    }
}

impl Drop for Tell {
    fn drop(&mut self) {
        if !self.told {
            let _ = self.to.send((self.seq, Arrived::default()));
        }
    }
}

/// A dead letter to pass on.
pub struct Handed {
    pub msg: MessageRef,
    /// Queues that have it already.
    pub at: Vec<String>,
    /// Which try this is, from 1.
    pub tries: u32,
    /// It stays until every queue took it (`at-least-once`).
    pub keep: bool,
    pub tell: Tell,
}

struct Letter {
    entry: Entry,
    reason: Reason,
    at: Vec<String>,
    tries: u32,
    stuck: bool,
}

pub(super) struct Letters {
    all: HashMap<u64, Letter>,
    /// Those not tried yet, in the order they came. The others are out.
    next: VecDeque<u64>,
    /// Those of them that came back, by when to try again.
    again: BTreeSet<(Instant, u64)>,
    bytes: u64,
    out_bytes: u64,
    stuck: u64,
    to: mpsc::UnboundedSender<(u64, Arrived)>,
    answers: mpsc::UnboundedReceiver<(u64, Arrived)>,
    deleted: Arc<AtomicBool>,
}

/// One to send now.
pub(super) struct Going<'a> {
    pub entry: &'a Entry,
    pub reason: Reason,
    pub at: Vec<String>,
    pub tries: u32,
    pub tell: Tell,
}

impl Letters {
    pub fn new() -> Box<Self> {
        let (to, answers) = mpsc::unbounded_channel();
        Box::new(Letters { all: HashMap::new(), next: VecDeque::new(), again: BTreeSet::new(), bytes: 0, out_bytes: 0, stuck: 0, to, answers, deleted: Arc::default() })
    }

    /// The queue is deleted: those on their way have nowhere to stay any more.
    pub fn delete(&self) {
        self.deleted.store(true, Ordering::Release);
    }

    pub fn tell(&self, seq: u64) -> Tell {
        Tell { seq, to: self.to.clone(), deleted: Some(self.deleted.clone()), told: false }
    }

    pub fn len(&self) -> u64 {
        self.all.len() as u64
    }

    /// Whether some can still leave: they're on their way, or it's their turn next. Not once all
    /// that are out have been tried in vain for a while, and the others wait behind them.
    pub fn moving(&self) -> bool {
        (self.all.len() - self.next.len()) as u64 > self.stuck || (self.room() && !self.next.is_empty())
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Those that have been tried in vain for a while.
    pub fn stuck(&self) -> u64 {
        self.stuck
    }

    pub fn get(&self, seq: u64) -> Option<(&Entry, Reason)> {
        self.all.get(&seq).map(|l| (&l.entry, l.reason))
    }

    pub fn push(&mut self, entry: Entry, reason: Reason) {
        self.bytes += entry.size;
        self.next.push_back(entry.seq);
        self.all.insert(entry.seq, Letter { entry, reason, at: Vec::new(), tries: 0, stuck: false });
    }

    fn room(&self) -> bool {
        self.all.len() - self.next.len() < OUT && self.out_bytes < OUT_BYTES
    }

    /// When there's one to send, if no answer comes before. `held`: the vhost has to wait, and one
    /// lot of them on its way is enough to know when that's over.
    pub fn due(&self, held: bool) -> Option<Instant> {
        if held && self.all.len() > self.next.len() + self.again.len() {
            return None;
        }
        if self.room() && !self.next.is_empty() {
            return Some(Instant::now());
        }
        self.again.first().map(|(at, _)| *at)
    }

    /// The next one to send. It's on its way from here on.
    pub fn send(&mut self) -> Option<Going<'_>> {
        let seq = match self.again.first() {
            Some((at, _)) if *at <= Instant::now() => self.again.pop_first()?.1,
            _ if self.room() => {
                let seq = self.next.pop_front()?;
                self.out_bytes += self.all.get(&seq)?.entry.size;
                seq
            }
            _ => return None,
        };
        let l = self.all.get_mut(&seq)?;
        l.tries += 1;
        let tell = Tell { seq, to: self.to.clone(), deleted: Some(self.deleted.clone()), told: false };
        Some(Going { entry: &l.entry, reason: l.reason, at: l.at.clone(), tries: l.tries, tell })
    }

    /// Wait for the next answer.
    pub async fn answer(&mut self) -> (u64, Arrived) {
        match self.answers.recv().await {
            Some(a) => a,
            None => std::future::pending().await, // never: `to` is right here
        }
    }

    pub fn next_answer(&mut self) -> Option<(u64, Arrived)> {
        self.answers.try_recv().ok()
    }

    /// Take an answer in. The message, if nothing is left to try: it has left. Otherwise it's
    /// tried again later.
    pub fn arrived(&mut self, seq: u64, a: Arrived) -> Option<Entry> {
        let l = self.all.get_mut(&seq)?;
        if a.done {
            return self.remove(seq, true).map(|l| l.entry);
        }
        for q in a.at {
            if !l.at.contains(&q) {
                l.at.push(q);
            }
        }
        if l.tries >= STUCK && !l.stuck {
            l.stuck = true;
            self.stuck += 1;
        }
        self.again.insert((Instant::now() + wait_after(l.tries), seq));
        None
    }

    /// All that aren't on their way right now, in the order they came, and who has each already.
    pub fn give_up(&mut self) -> Vec<(Entry, Reason, Vec<String>)> {
        let back = std::mem::take(&mut self.again).into_iter().map(|(_, seq)| seq);
        let mut seqs: Vec<(u64, bool)> = back.map(|s| (s, true)).chain(std::mem::take(&mut self.next).into_iter().map(|s| (s, false))).collect();
        seqs.sort_unstable();
        let mut out = Vec::with_capacity(seqs.len());
        for (seq, tried) in seqs {
            let Some(l) = self.remove(seq, tried) else { continue };
            out.push((l.entry, l.reason, l.at));
        }
        out
    }

    /// One to give up while there are more than these limits allow: the oldest of those that came
    /// back, then of those that wait. One on its way right now stays.
    pub fn over(&mut self, length: Option<u64>, bytes: Option<u64>) -> Option<Entry> {
        if length.is_none_or(|m| self.len() <= m) && bytes.is_none_or(|m| self.bytes <= m) {
            return None;
        }
        let (seq, tried) = match self.again.iter().copied().min_by_key(|(_, seq)| *seq) {
            Some(back) => {
                self.again.remove(&back);
                (back.1, true)
            }
            None => (self.next.pop_front()?, false),
        };
        self.remove(seq, tried).map(|l| l.entry)
    }

    /// Take one out of the counts. `sent`: it was sent at least once.
    fn remove(&mut self, seq: u64, sent: bool) -> Option<Letter> {
        let l = self.all.remove(&seq)?;
        self.bytes -= l.entry.size;
        if sent {
            self.out_bytes -= l.entry.size;
        }
        self.stuck -= l.stuck as u64;
        Some(l)
    }
}

#[cfg(test)]
mod tests {
    use crate::exchange::Dest;
    use crate::log::{Durable, FileStore, Log, LogStore};
    use crate::message::{Message, Properties};
    use crate::meta::SqliteMeta;
    use crate::queue::{Outcome, PublishResult, QueueRef};
    use crate::value::{FieldTable, FieldValue};
    use crate::vhost::{DeclareQueue, VHost};
    use crate::{Broker, BrokerConfig};
    use bytes::Bytes;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// Logs on disk. The queue `failed` can't write to its own while `full`.
    struct Disk {
        files: Arc<FileStore>,
        full: Arc<AtomicBool>,
    }

    struct MayBeFull {
        log: Arc<dyn Log>,
        full: Arc<AtomicBool>,
    }

    impl MayBeFull {
        fn room(&self) -> anyhow::Result<()> {
            if self.full.load(Ordering::SeqCst) { anyhow::bail!("no space left on device") } else { Ok(()) }
        }
    }

    #[async_trait::async_trait]
    impl Log for MayBeFull {
        async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
            self.room()?;
            self.log.append(entries).await
        }
        async fn append_pipelined(&self, entries: Vec<Bytes>) -> anyhow::Result<(u64, Durable)> {
            self.room()?;
            self.log.append_pipelined(entries).await
        }
        async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
            self.log.read(from, max, max_bytes).await
        }
        fn bounds(&self) -> (u64, u64) {
            self.log.bounds()
        }
        async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
            self.log.truncate_prefix(before).await
        }
        fn bytes(&self) -> u64 {
            self.log.bytes()
        }
        async fn destroy(&self) -> anyhow::Result<()> {
            self.log.destroy().await
        }
    }

    #[async_trait::async_trait]
    impl LogStore for Disk {
        async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
            let log = self.files.open(key, epoch).await?;
            Ok(if key.contains("/failed/") { Arc::new(MayBeFull { log, full: self.full.clone() }) } else { log })
        }
        fn describe(&self) -> String {
            "files".into()
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Dir(std::env::temp_dir().join(format!("mq-letters-test-{}", crate::rand_u64())))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn start(dir: &Path, full: &Arc<AtomicBool>) -> (Arc<Broker>, Arc<VHost>) {
        let meta = SqliteMeta::open(&dir.join("meta.db")).unwrap();
        let logs = Arc::new(Disk { files: FileStore::new(dir.join("logs")), full: full.clone() });
        let b = Broker::start(BrokerConfig::default(), meta, logs).await.unwrap();
        let vh = b.vhost("/").unwrap();
        (b, vh)
    }

    async fn declare(vh: &VHost, name: &str, args: &[(&str, FieldValue)]) -> QueueRef {
        let args: FieldTable = args.iter().cloned().collect();
        let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
        vh.declare_queue(d).await.unwrap().queue
    }

    /// A queue of at most two messages that keeps its dead letters until `dlx` has passed them on.
    async fn jobs(vh: &VHost) -> QueueRef {
        vh.declare_exchange("dlx", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let word = |s: &str| FieldValue::str(s.to_string());
        let args = [
            ("x-queue-type", word("quorum")),
            ("x-overflow", word("reject-publish")),
            ("x-max-length", FieldValue::I64(2)),
            ("x-dead-letter-exchange", word("dlx")),
            ("x-dead-letter-strategy", word("at-least-once")),
        ];
        declare(vh, "jobs", &args).await
    }

    async fn bound(vh: &VHost, name: &str, args: &[(&str, FieldValue)]) -> QueueRef {
        let q = declare(vh, name, args).await;
        vh.bind("dlx", Dest::queue(name), "", FieldTable::new(), None).await.unwrap();
        q
    }

    async fn put(q: &QueueRef, body: &'static str) -> PublishResult {
        let props = Properties { delivery_mode: Some(2), ..Default::default() };
        q.publish_wait(Arc::new(Message::new("", "jobs", props, Bytes::from_static(body.as_bytes()))), None).await.unwrap()
    }

    /// Take one and give it up.
    async fn reject(q: &QueueRef) {
        let d = q.get(1, false).await.unwrap().expect("a message");
        q.settle(1, vec![d.seq], Outcome::Reject).await;
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn leaving(q: &QueueRef) -> u64 {
        q.shared.leaving.load(Ordering::Relaxed)
    }

    async fn bodies(q: &QueueRef) -> Vec<Bytes> {
        q.peek(0, 10).await.unwrap().into_iter().map(|p| p.msg.body.clone()).collect()
    }

    #[tokio::test]
    async fn a_dead_letter_stays_until_the_next_queue_has_stored_it() {
        let (dir, full) = (Dir::new(), Arc::new(AtomicBool::new(true)));
        let (_b, vh) = start(&dir.0, &full).await;
        let q = jobs(&vh).await;
        let failed = bound(&vh, "failed", &[]).await;
        let (one, two) = (put(&q, "one").await, put(&q, "two").await);
        assert_eq!((one, two), (PublishResult::Accepted, PublishResult::Accepted));
        reject(&q).await;
        until("the letter waits", || leaving(&q) == 1).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!((leaving(&q), q.shared.dead_lettered.load(Ordering::Relaxed)), (1, 0));
        // It still takes a place, or a queue whose letters can't leave would grow for ever. There's
        // one again as soon as it leaves.
        assert_eq!(put(&q, "three").await, PublishResult::Failed);

        full.store(false, Ordering::SeqCst);
        until("the letter leaves", || leaving(&q) == 0).await;
        assert_eq!(bodies(&failed).await, [&b"one"[..]], "and nothing of the tries before");
        assert_eq!(q.shared.dead_lettered.load(Ordering::Relaxed), 1);
        assert_eq!(put(&q, "three").await, PublishResult::Accepted);
        assert_eq!(vh.stats.dead_letters_dropped.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_dead_letter_with_nowhere_to_go_outlives_a_restart_and_isnt_handed_out_again() {
        let (dir, full) = (Dir::new(), Arc::new(AtomicBool::new(false)));
        let (b, vh) = start(&dir.0, &full).await;
        let q = jobs(&vh).await;
        put(&q, "one").await;
        reject(&q).await;
        until("the letter waits", || leaving(&q) == 1).await;
        assert!(!vh.can_sleep(), "asleep, nobody would try again");
        b.stop().await;
        drop((q, vh, b));

        let (b, vh) = start(&dir.0, &full).await;
        let q = vh.queue("jobs").unwrap();
        assert!(q.get(1, true).await.unwrap().is_none(), "a rejected message came back");
        assert_eq!(leaving(&q), 1);
        let failed = bound(&vh, "failed", &[]).await;
        until("the letter leaves", || leaving(&q) == 0).await;
        assert_eq!(bodies(&failed).await, [&b"one"[..]]);
        b.stop().await;
        drop((q, failed, vh, b));

        let (_b, vh) = start(&dir.0, &full).await;
        assert_eq!(leaving(&vh.queue("jobs").unwrap()), 0);
        assert_eq!(bodies(&vh.queue("failed").unwrap()).await, [&b"one"[..]]);
    }

    #[tokio::test]
    async fn a_second_try_leaves_out_the_queues_that_have_the_letter() {
        let (dir, full) = (Dir::new(), Arc::new(AtomicBool::new(false)));
        let (_b, vh) = start(&dir.0, &full).await;
        let q = jobs(&vh).await;
        let has_room = bound(&vh, "has-room", &[]).await;
        let small = bound(&vh, "small", &[("x-max-length", FieldValue::I64(1)), ("x-overflow", FieldValue::str("reject-publish".to_string()))]).await;
        put(&small, "in the way").await;
        put(&q, "one").await;
        reject(&q).await;
        until("the first queue has it", || has_room.shared.ready.load(Ordering::Relaxed) == 1).await;
        // Tried again meanwhile, at least once.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(leaving(&q), 1);
        small.purge().await.unwrap();
        until("the letter leaves", || leaving(&q) == 0).await;
        assert_eq!((bodies(&has_room).await, bodies(&small).await), (vec![Bytes::from_static(b"one")], vec![Bytes::from_static(b"one")]));
    }

    /// A next queue that stores nothing for minutes: no more letters stay than their queue may hold.
    #[tokio::test]
    async fn letters_nobody_takes_stay_within_their_queues_limits() {
        let (dir, full) = (Dir::new(), Arc::new(AtomicBool::new(true)));
        let (_b, vh) = start(&dir.0, &full).await;
        vh.declare_exchange("dlx", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let args = [("x-dead-letter-exchange", FieldValue::str("dlx".to_string())), ("x-max-length", FieldValue::I64(2))];
        let drops = declare(&vh, "drops", &args).await;
        let refuses = declare(&vh, "refuses", &[args.as_slice(), &[("x-overflow", FieldValue::str("reject-publish".to_string()))]].concat()).await;
        bound(&vh, "failed", &[]).await;
        for q in [&drops, &refuses] {
            for body in ["1", "2", "3", "4"] {
                assert_eq!(put(q, body).await, PublishResult::Accepted, "on their way they don't count");
                reject(q).await;
            }
        }
        until("all are on their way", || (leaving(&drops), leaving(&refuses)) == (4, 4)).await;
        // The minutes between the tries go by at once.
        tokio::time::pause();
        until("nobody took them for a while", || drops.shared.dropped.load(Ordering::Relaxed) > 0 && refuses.shared.stuck.load(Ordering::Relaxed) == 4).await;
        until("the oldest are given up", || leaving(&drops) == 2).await;
        assert_eq!((leaving(&refuses), put(&refuses, "5").await), (4, PublishResult::Rejected));
        assert_eq!((drops.shared.dropped.load(Ordering::Relaxed), vh.stats.dead_letters_dropped.load(Ordering::Relaxed)), (2, 2));
        full.store(false, Ordering::SeqCst);
        until("the others leave", || leaving(&drops) + leaving(&refuses) == 0).await;
    }

    /// Without the strategy a letter that's refused, or leads nowhere, is dropped, as in RabbitMQ.
    #[tokio::test]
    async fn by_default_a_letter_nobody_takes_is_dropped_and_counted() {
        let (dir, full) = (Dir::new(), Arc::new(AtomicBool::new(false)));
        let (_b, vh) = start(&dir.0, &full).await;
        vh.declare_exchange("dlx", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let q = declare(&vh, "jobs", &[("x-dead-letter-exchange", FieldValue::str("dlx".to_string()))]).await;
        let dropped = || vh.stats.dead_letters_dropped.load(Ordering::Relaxed);
        put(&q, "nowhere to go").await;
        reject(&q).await;
        until("the first is counted", || dropped() == 1).await;

        let small = bound(&vh, "small", &[("x-max-length", FieldValue::I64(1)), ("x-overflow", FieldValue::str("reject-publish".to_string()))]).await;
        put(&small, "in the way").await;
        until("it's full", || small.shared.ready.load(Ordering::Relaxed) == 1).await;
        put(&q, "refused").await;
        reject(&q).await;
        until("the second is counted", || dropped() == 2).await;
        until("the queue has let go of both", || leaving(&q) == 0).await;
        assert_eq!((q.shared.messages(), bodies(&small).await), (0, vec![Bytes::from_static(b"in the way")]));
    }
}
