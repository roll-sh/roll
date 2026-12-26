//! When a vhost may move messages on by itself.
//!
//! A message that runs out, a queue over its length, a delayed message that falls due: nobody
//! waits for an answer, so they can wait. They do while the vhost is being put together, when
//! the queue or the binding they lead to may not be there yet, and from the moment it stops,
//! when that queue may have stopped already.

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Open, except while its vhost is put together, and closed for good when that stops.
#[derive(Clone)]
pub struct Gate(Arc<Semaphore>);

/// Held for as long as a message is on its way: a vhost that stops waits for it.
pub type Pass = OwnedSemaphorePermit;

const ALL: u32 = u32::MAX >> 3;

impl Default for Gate {
    fn default() -> Self {
        Gate(Arc::new(Semaphore::new(ALL as usize)))
    }
}

impl Gate {
    /// For what's left of a vhost that's gone.
    pub(crate) fn closed() -> Self {
        let g = Self::default();
        g.0.close();
        g
    }

    /// Before the vhost's first queue starts: none gets a pass until [`Gate::open`].
    pub(crate) fn shut(&self) {
        self.0.forget_permits(ALL as usize);
    }

    /// Everything a message can lead to is there.
    pub(crate) fn open(&self) {
        self.0.add_permits(ALL as usize);
    }

    /// Leave to move a message on, or `None` while it has to wait.
    pub fn pass(&self) -> Option<Pass> {
        self.0.clone().try_acquire_owned().ok()
    }

    /// Wait for that leave. Never comes back once the gate is closed.
    pub async fn opened(&self) -> Pass {
        match self.0.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => std::future::pending().await,
        }
    }

    /// Give no more leave, and wait up to `wait` for the messages on their way to arrive.
    pub(crate) async fn close(&self, wait: Duration) {
        // Asking for every pass takes the free ones at once, so nobody gets one from here on.
        // They're kept until the gate is closed: given back before, whoever waits would get one.
        let mut all = std::pin::pin!(self.0.acquire_many(ALL));
        let taken = tokio::time::timeout(wait, all.as_mut()).await;
        self.0.close();
        drop(taken);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::Dest;
    use crate::log::{FileStore, Log, LogStore, MemStore};
    use crate::message::{Message, Properties};
    use crate::meta::{MemMeta, SqliteMeta};
    use crate::queue::{ConfirmTicket, ConsumerSink, ConsumerSpec, Delivery, QueueRef};
    use crate::value::{FieldTable, FieldValue};
    use crate::vhost::{DeclareQueue, VHost};
    use crate::{Broker, BrokerConfig};
    use bytes::Bytes;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;

    /// Longer than anything below lives: `failed` opens, and `held` stops, this slowly.
    const SLOW: Duration = Duration::from_millis(1500);
    const LIVES_MS: i64 = 400;

    /// Logs on disk, of which the queue `failed` is slow to open (a long log to read).
    struct Disk {
        files: Arc<FileStore>,
        slow: bool,
    }

    #[async_trait::async_trait]
    impl LogStore for Disk {
        async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
            if self.slow && key.contains("/failed/") {
                tokio::time::sleep(SLOW).await;
            }
            self.files.open(key, epoch).await
        }
        fn describe(&self) -> String {
            "files".into()
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Dir(std::env::temp_dir().join(format!("mq-gate-test-{}", crate::rand_u64())))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn start(dir: &Path, slow: bool) -> (Arc<Broker>, Arc<VHost>) {
        let meta = SqliteMeta::open(&dir.join("meta.db")).unwrap();
        let logs = Arc::new(Disk { files: FileStore::new(dir.join("logs")), slow });
        let b = Broker::start(BrokerConfig::default(), meta, logs).await.unwrap();
        let vh = b.vhost("/").unwrap();
        (b, vh)
    }

    async fn declare(vh: &VHost, name: &str, args: FieldTable) -> QueueRef {
        let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
        vh.declare_queue(d).await.unwrap().queue
    }

    /// A queue whose messages run out after [`LIVES_MS`] and go to `exchange`.
    async fn jobs(vh: &VHost, exchange: &str) -> QueueRef {
        let mut args = FieldTable::new();
        args.insert("x-message-ttl", FieldValue::I64(LIVES_MS));
        args.insert("x-dead-letter-exchange", exchange);
        declare(vh, "jobs", args).await
    }

    async fn failed(vh: &VHost, exchange: &str) -> QueueRef {
        vh.declare_exchange(exchange, "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let q = declare(vh, "failed", FieldTable::new()).await;
        vh.bind(exchange, Dest::queue("failed"), "", FieldTable::new(), None).await.unwrap();
        q
    }

    fn persistent(body: &'static str, headers: Option<FieldTable>) -> Message {
        let props = Properties { delivery_mode: Some(2), headers, ..Default::default() };
        Message::new("", "jobs", props, Bytes::from_static(body.as_bytes()))
    }

    /// The bodies in `q` once there are `n`, or what's there after five seconds.
    async fn arrived(q: &QueueRef, n: usize) -> Vec<Bytes> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut got: Vec<Bytes> = q.peek(0, 10).await.unwrap().into_iter().map(|p| p.msg.body.clone()).collect();
            if got.len() >= n || std::time::Instant::now() > until {
                got.sort();
                return got;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn what_ran_out_while_the_broker_was_down_arrives_once_the_vhost_is_whole() {
        let dir = Dir::new();
        let (b, vh) = start(&dir.0, false).await;
        failed(&vh, "dlx").await;
        let q = jobs(&vh, "dlx").await;
        let mut args = FieldTable::new();
        args.insert("x-delayed-type", "fanout");
        vh.declare_exchange("later", "x-delayed-message", true, false, false, args, false).await.unwrap();
        vh.bind("later", Dest::queue("failed"), "", FieldTable::new(), None).await.unwrap();
        q.publish_wait(Arc::new(persistent("ran out", None)), None).await.unwrap();
        let mut delay = FieldTable::new();
        delay.insert("x-delay", FieldValue::I64(LIVES_MS));
        let (stored, wrote) = tokio::sync::oneshot::channel();
        let ticket = ConfirmTicket::new(move |ok| {
            let _ = stored.send(ok);
        });
        vh.publish("later", persistent("fell due", Some(delay)), Some(ticket)).await.unwrap();
        assert!(wrote.await.unwrap());
        b.stop().await;
        drop((q, vh, b));
        tokio::time::sleep(Duration::from_millis(LIVES_MS as u64 + 200)).await;

        // `failed` and the bindings are there long after `jobs` and `later` are.
        let (_b, vh) = start(&dir.0, true).await;
        let got = arrived(&vh.queue("failed").unwrap(), 2).await;
        assert_eq!(got, [&b"fell due"[..], b"ran out"]);
        assert_eq!(vh.stats.dead_letters_dropped.load(Ordering::Relaxed), 0);
    }

    /// A consumer whose queue takes a while to stop.
    struct Slow;

    impl ConsumerSink for Slow {
        fn has_credit(&self) -> bool {
            false
        }
        fn deliver(&self, _: Delivery) {}
        fn cancelled(&self, _: &str) {
            std::thread::sleep(SLOW);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn nothing_runs_out_into_a_queue_that_has_stopped() {
        let dir = Dir::new();
        let (b, vh) = start(&dir.0, false).await;
        failed(&vh, "dlx").await;
        let q = jobs(&vh, "dlx").await;
        // Queues stop by name: `failed`, then `held` for as long as it takes, then `jobs`.
        let held = declare(&vh, "held", FieldTable::new()).await;
        let spec = ConsumerSpec { tag: "c".into(), channel: 1, conn: 1, no_ack: false, exclusive: false, priority: 0, args: FieldTable::new(), sink: Arc::new(Slow) };
        held.consume(spec).await.unwrap();
        q.publish_wait(Arc::new(persistent("job", None)), None).await.unwrap();
        b.stop().await;
        drop((q, held, vh, b));

        let (_b, vh) = start(&dir.0, false).await;
        assert_eq!(arrived(&vh.queue("failed").unwrap(), 1).await, [&b"job"[..]]);
    }

    #[tokio::test]
    async fn a_dead_letter_that_leads_nowhere_is_counted() {
        let b = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
        let vh = b.vhost("/").unwrap();
        let q = jobs(&vh, "nobody-made-this").await;
        q.publish_wait(Arc::new(persistent("job", None)), None).await.unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while vh.stats.dead_letters_dropped.load(Ordering::Relaxed) == 0 {
            assert!(std::time::Instant::now() < until, "a message was dropped and nothing counted it");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(b.dead_letters_dropped.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_queue_that_expires_passes_on_what_waited_first() {
        let dir = Dir::new();
        let (b, vh) = start(&dir.0, false).await;
        failed(&vh, "dlx").await;
        let mut args = FieldTable::new();
        args.insert("x-message-ttl", FieldValue::I64(LIVES_MS));
        args.insert("x-dead-letter-exchange", "dlx");
        // Over before `failed` has opened, as the message's time is.
        args.insert("x-expires", FieldValue::I64(SLOW.as_millis() as i64 / 2));
        let q = declare(&vh, "jobs", args).await;
        q.publish_wait(Arc::new(persistent("job", None)), None).await.unwrap();
        b.stop().await;
        drop((q, vh, b));

        let (_b, vh) = start(&dir.0, true).await;
        assert_eq!(arrived(&vh.queue("failed").unwrap(), 1).await, [&b"job"[..]]);
    }
}
