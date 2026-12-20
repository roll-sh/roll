//! A background writer that batches rows a request doesn't need to wait for (audit rows): a
//! request hands its row over and goes on, and the writer writes what's queued together.
//!
//! No timer: the writer waits for a row, takes whatever else is queued (up to its batch), and
//! writes them, so a lone row is written at once and rows batch by themselves under load. Rows
//! the database refused (an outage, a failover) are kept and tried again with backoff, with
//! what's queued meanwhile, for as long as it takes: never dropped. A full queue hands a row back
//! to its caller ([`Batcher::queue`]), or makes it wait for room ([`Batcher::send`]).
//!
//! Rows still queued when the process stops are written by [`Batcher::flush`], which the host
//! calls at shutdown; the writer's thread ends once its [`Batcher`] is dropped and what was
//! queued is written.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

/// The writer's waits between tries at rows the database refused: from 100 ms, doubling, to 5 s
/// (each try is a write, which code-sql itself retries for about 10 s on Postgres).
const RETRY_MIN: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);

pub struct Batcher<T> {
    tx: SyncSender<T>,
    /// Rows handed to the writer, and rows it has written, ever ([`Batcher::flush`]).
    queued: AtomicU64,
    written: Arc<AtomicU64>,
}

impl<T: Send + 'static> Batcher<T> {
    /// A writer on a thread named `name`, holding at most `queue` rows and writing at most `batch`
    /// at a time with `write`, which answers the positions of the rows it didn't write (kept and
    /// tried again).
    pub fn spawn(name: &str, queue: usize, batch: usize, write: impl FnMut(&[T]) -> Vec<usize> + Send + 'static) -> std::io::Result<Batcher<T>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(queue);
        let written = Arc::new(AtomicU64::new(0));
        let w = written.clone();
        std::thread::Builder::new().name(name.into()).spawn(move || writer(rx, batch, w, write))?;
        Ok(Batcher { tx, queued: AtomicU64::new(0), written })
    }

    /// Hand a row to the writer without waiting: a full queue (or a writer that's gone) hands it
    /// back, for the caller to write itself.
    pub fn queue(&self, row: T) -> Option<T> {
        match self.tx.try_send(row) {
            Ok(()) => {
                self.queued.fetch_add(1, Ordering::SeqCst);
                None
            }
            Err(TrySendError::Full(row) | TrySendError::Disconnected(row)) => Some(row),
        }
    }

    /// Hand a row to the writer, waiting for room in its queue; `Err` gives it back when the
    /// writer is gone.
    pub fn send(&self, row: T) -> Result<(), T> {
        self.tx.send(row).map_err(|e| e.0)?;
        self.queued.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Wait (at most `max`) for the rows handed over before this call to be written: at shutdown,
    /// so a rolling restart keeps them, and before reading what they're written to. Whether they
    /// were. The writer writes in the order rows came, except that a row the database refuses on
    /// its own may be passed by later ones (counted as one of them).
    pub fn flush(&self, max: Duration) -> bool {
        let target = self.queued.load(Ordering::SeqCst);
        let until = Instant::now() + max;
        while self.written.load(Ordering::SeqCst) < target {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

fn writer<T>(rx: Receiver<T>, max: usize, written: Arc<AtomicU64>, mut write: impl FnMut(&[T]) -> Vec<usize>) {
    let mut batch: Vec<T> = Vec::new();
    let mut wait = RETRY_MIN;
    loop {
        if batch.is_empty() {
            let Ok(first) = rx.recv() else { return };
            batch.push(first);
            wait = RETRY_MIN;
        }
        while batch.len() < max {
            match rx.try_recv() {
                Ok(row) => batch.push(row),
                Err(_) => break,
            }
        }
        let failed = write(&batch);
        written.fetch_add((batch.len() - failed.len()) as u64, Ordering::SeqCst);
        if failed.is_empty() {
            batch.clear();
            continue;
        }
        batch = batch.into_iter().enumerate().filter(|(i, _)| failed.contains(i)).map(|(_, row)| row).collect();
        tracing::warn!(writer = std::thread::current().name().unwrap_or(""), rows = batch.len(), wait_ms = wait.as_millis() as u64, "rows not written yet (the database refused them): kept, and tried again");
        std::thread::sleep(wait);
        wait = (wait * 2).min(RETRY_MAX);
    }
}
