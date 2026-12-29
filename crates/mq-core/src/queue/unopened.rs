//! Stands in for a queue that is declared but whose log can't be opened right now. What's sent to it
//! waits, and is refused after [`PATIENCE`]. Meanwhile it's tried again, for as long as it takes.

use super::stream::StreamCmd;
use super::{QueueCmd, QueueHandle, QueueMeta, QueueRef, QueueShared, QueueType};
use crate::error::{AmqpError, Result};
use crate::vhost::VHost;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;
use tracing::{error, info, warn};

/// How long what's sent to the queue waits for it.
const PATIENCE: Duration = Duration::from_secs(30);
/// How often it's said that the queue still can't be opened.
const SAY_AGAIN: Duration = Duration::from_secs(60);
/// How long whoever needs it at once waits for it to open.
pub(crate) const OPENS_WITHIN: Duration = PATIENCE;
/// Between two tries, at most.
const TRY_AGAIN: Duration = Duration::from_secs(5);
const MAILBOX: usize = 4096;

/// Put the queue `meta` into its vhost, or something in its place until it opens: after `within` at
/// the latest.
pub(crate) async fn open(vh: &Arc<VHost>, meta: QueueMeta, within: Duration) {
    // In a task of its own, so that a panic is one more way not to open.
    let mut first = tokio::spawn({
        let (vh, meta) = (vh.clone(), meta.clone());
        async move { vh.start_queue(meta).await }
    });
    match tokio::time::timeout(within, &mut first).await.map(|r| r.unwrap_or_else(|e| Err(panicked(&meta, e)))) {
        Ok(Ok(q)) => vh.restore_queue(q),
        Err(_) => stand_in(vh, meta, Some(first)),
        Ok(Err(e)) => {
            warn!(vhost = %vh.name, queue = %meta.name, error = %e, "a queue can't be opened; trying again, and what's sent to it waits");
            stand_in(vh, meta, None)
        }
    }
}

fn panicked(meta: &QueueMeta, e: JoinError) -> AmqpError {
    AmqpError::internal(format!("queue '{}': opening it panicked: {e}", meta.name))
}

fn stand_in(vh: &Arc<VHost>, meta: QueueMeta, trying: Option<JoinHandle<Result<QueueRef>>>) {
    let kind = vh.kind_of(&meta).unwrap_or(QueueType::Classic);
    let shared = Arc::new(QueueShared::default());
    shared.unopened.store(true, Ordering::Release);
    let (tx, rx) = mpsc::channel(MAILBOX);
    let (stx, srx) = mpsc::channel(MAILBOX);
    let mut handle = QueueHandle::new(meta.clone(), kind, shared.clone(), tx);
    if kind == QueueType::Stream {
        handle = handle.with_stream(stx);
    }
    let handle = Arc::new(handle);
    let me = Arc::downgrade(&handle);
    // In its place before the first try: only what is there is replaced.
    vh.restore_queue(handle);
    tokio::spawn(Unopened { vh: Arc::downgrade(vh), me, meta, trying: trying.map(Try), shared, rx, srx }.run());
}

struct Unopened {
    vh: Weak<VHost>,
    me: Weak<QueueHandle>,
    meta: QueueMeta,
    /// The first try, if it still goes on.
    trying: Option<Try>,
    shared: Arc<QueueShared>,
    rx: mpsc::Receiver<QueueCmd>,
    srx: mpsc::Receiver<StreamCmd>,
}

/// A try to open it. Given up with whoever waits for it.
struct Try(JoinHandle<Result<QueueRef>>);

impl Drop for Try {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Unopened {
    async fn run(mut self) {
        let Some((q, held)) = self.wait().await else { return };
        info!(vhost = %self.meta.vhost, queue = %self.meta.name, "the queue is open");
        for c in held {
            if q.stream_send(c).await.is_err() {
                return;
            }
        }
        // Whoever still has this handle, a consumer's channel for one, goes on through it.
        loop {
            tokio::select! {
                c = self.rx.recv() => match c {
                    // It was on its way when the queue took its place: behind what its sender sent
                    // since it would be out of order. Its sender hears no.
                    Some(QueueCmd::Publish { .. }) => {}
                    Some(c) => {
                        if q.send(c).await.is_err() {
                            return;
                        }
                    }
                    None => return,
                },
                Some(c) = self.srx.recv() => {
                    if q.stream_send(c).await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// Until the queue is open and in its place, with all that waited but the stream commands
    /// returned here, or nobody needs it.
    async fn wait(&mut self) -> Option<(QueueRef, Vec<StreamCmd>)> {
        let since = Instant::now();
        let mut stop = self.shared.stopping.subscribe();
        let (mut held, mut held_stream) = (Vec::new(), Vec::new());
        let (mut tries, mut said) = (1u32, since);
        let mut trying = self.trying.take();
        let mut next = since + Duration::from_millis(100);
        let mut patient = true;
        loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|s| *s) => return None,
                // Before what comes in, or a flood of it would hold these up.
                _ = tokio::time::sleep_until(since + PATIENCE), if patient => {
                    patient = false;
                    held_stream.clear();
                    held.drain(..).for_each(|c| _ = self.refuse(c));
                }
                _ = tokio::time::sleep_until(next), if trying.is_none() => {
                    let vh = self.vh.upgrade()?;
                    let meta = self.meta.clone();
                    trying = Some(Try(tokio::spawn(async move { vh.start_queue(meta).await })));
                }
                r = async { (&mut trying.as_mut().expect("guarded").0).await }, if trying.is_some() => {
                    trying = None;
                    let e = match r {
                        Ok(Ok(q)) => {
                            let vh = self.vh.upgrade()?;
                            let replaced = vh.replace_queue(&self.me, &q, || {
                                held.drain(..).for_each(|c| q.pass_on(c));
                                while let Ok(c) = self.rx.try_recv() {
                                    q.pass_on(c);
                                }
                            });
                            if !replaced {
                                // Deleted while it was being opened, on another node.
                                drop(q);
                                vh.forget_placed(&self.meta.name);
                                return None;
                            }
                            return Some((q, held_stream));
                        }
                        Ok(Err(e)) => e,
                        Err(e) => panicked(&self.meta, e),
                    };
                    tries += 1;
                    next = Instant::now() + (Duration::from_millis(100) * tries).min(TRY_AGAIN);
                    if said.elapsed() >= SAY_AGAIN {
                        said = Instant::now();
                        error!(vhost = %self.meta.vhost, queue = %self.meta.name, error = %e, tries, for_s = since.elapsed().as_secs(), "a queue still can't be opened; what's sent to it is refused");
                    }
                }
                c = self.rx.recv() => {
                    let c = c?;
                    let waits = matches!(c, QueueCmd::Publish { .. } | QueueCmd::Consume { .. } | QueueCmd::Get { .. } | QueueCmd::Lease { .. });
                    if waits && patient && held.len() < MAILBOX {
                        held.push(c);
                    } else if self.refuse(c) {
                        return None;
                    }
                }
                Some(c) = self.srx.recv() => {
                    if patient && held_stream.len() < MAILBOX {
                        held_stream.push(c);
                    }
                }
            }
        }
    }

    /// Dropping a publish's ticket says no to its sender, dropping a reply that it can't be opened.
    /// Whether that was the end: a queue that can't be opened can still be deleted.
    fn refuse(&self, c: QueueCmd) -> bool {
        match c {
            QueueCmd::Consume { reply, .. } => _ = reply.send(Err(super::unopened(&self.meta))),
            QueueCmd::Get { reply, .. } => _ = reply.send(Err(super::unopened(&self.meta))),
            QueueCmd::Consumers { reply } => _ = reply.send(Vec::new()),
            QueueCmd::Delete { reply, .. } => {
                warn!(vhost = %self.meta.vhost, queue = %self.meta.name, "deleted without having been opened; its log stays in storage");
                self.shared.deleted.store(true, Ordering::Release);
                if let Some(vh) = self.vh.upgrade() {
                    vh.removed(&self.meta.name);
                }
                let _ = reply.send(Ok(0));
                return true;
            }
            _ => {}
        }
        false
    }
}
