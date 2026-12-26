//! What jobs on one of roll's own machines send, on its one link: each job's output, what it
//! used and its end, as numbered pieces ([`agent_proto::ci::Piece`]) kept until roll took them. A
//! link that drops is picked up where roll left off.
//!
//! A job that prints faster than roll takes it waits at [`WINDOW`], and the job with it; the
//! others don't: every job with something to send gets its turn.

use crate::job::Halt;
use agent_proto::ci::{Piece, PieceKind};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::{Notify, watch};

/// What one job may have on the way.
const WINDOW: usize = 1 << 20;

#[derive(Default)]
pub(crate) struct Wire {
    jobs: Mutex<Jobs>,
    /// There's something to send.
    pub more: Notify,
    /// roll took something, or let go of a job: one that waited may go on.
    took: Notify,
}

#[derive(Default)]
struct Jobs {
    held: BTreeMap<String, Lane>,
    /// The job that sent last: the next turn is the one after it.
    last: String,
}

struct Lane {
    /// The last piece made, and the last one put on this link.
    made: u64,
    sent: u64,
    /// Pieces roll hasn't taken, oldest first.
    pieces: VecDeque<Piece>,
    bytes: usize,
    halt: watch::Sender<Option<Halt>>,
    ended: bool,
}

impl Wire {
    pub fn open(&self, job: &str, halt: watch::Sender<Option<Halt>>) {
        self.jobs.lock().unwrap().held.insert(job.to_string(), Lane { made: 0, sent: 0, pieces: VecDeque::new(), bytes: 0, halt, ended: false });
    }

    pub fn holds(&self, job: &str) -> bool {
        self.jobs.lock().unwrap().held.contains_key(job)
    }

    pub fn held(&self) -> Vec<String> {
        self.jobs.lock().unwrap().held.keys().cloned().collect()
    }

    /// Hand a piece over, once there's room for it: `false` when roll let go of the job, which
    /// takes nothing more.
    pub async fn send(&self, job: &str, kind: PieceKind, data: Vec<u8>) -> bool {
        loop {
            let took = self.took.notified();
            tokio::pin!(took);
            took.as_mut().enable();
            {
                let mut jobs = self.jobs.lock().unwrap();
                let Some(l) = jobs.held.get_mut(job) else { return false };
                // One larger than the window goes alone.
                if l.bytes == 0 || l.bytes + data.len() <= WINDOW {
                    l.made += 1;
                    l.bytes += data.len();
                    l.ended |= kind == PieceKind::Ended;
                    l.pieces.push_back(Piece { job: job.to_string(), seq: l.made, kind, data });
                    drop(jobs);
                    self.more.notify_one();
                    return true;
                }
            }
            took.await;
        }
    }

    pub fn ready(&self) -> bool {
        self.jobs.lock().unwrap().held.values().any(|l| l.made > l.sent)
    }

    /// The next piece to put on the link, each job in its turn.
    pub fn next(&self) -> Option<Vec<u8>> {
        let jobs = &mut *self.jobs.lock().unwrap();
        let ready = |l: &Lane| l.made > l.sent;
        let after = jobs.held.range::<String, _>((std::ops::Bound::Excluded(&jobs.last), std::ops::Bound::Unbounded)).find(|(_, l)| ready(l));
        let job = after.or_else(|| jobs.held.iter().find(|(_, l)| ready(l))).map(|(j, _)| j.clone())?;
        let l = jobs.held.get_mut(&job)?;
        l.sent += 1;
        jobs.last = job;
        l.pieces.iter().find(|p| p.seq == l.sent).map(Piece::encode)
    }

    /// roll has `job` up to `seq`; it lets go of one whose end it has.
    pub fn took(&self, job: &str, seq: u64) {
        {
            let mut jobs = self.jobs.lock().unwrap();
            let Some(l) = jobs.held.get_mut(job) else { return };
            while l.pieces.front().is_some_and(|p| p.seq <= seq) {
                l.bytes -= l.pieces.pop_front().map_or(0, |p| p.data.len());
            }
            // On a new link roll may be further than the first piece still held.
            l.sent = l.sent.max(seq.min(l.made));
            if l.ended && l.pieces.is_empty() {
                jobs.held.remove(job);
            }
        }
        self.took.notify_waiters();
    }

    /// A new link: what roll isn't known to have goes again (it takes each piece once).
    pub fn relink(&self) {
        for l in self.jobs.lock().unwrap().held.values_mut() {
            l.sent = l.pieces.front().map_or(l.made, |p| p.seq - 1);
        }
        self.more.notify_one();
    }

    /// Stop a job; what it printed still goes.
    pub fn stop(&self, job: &str) {
        if let Some(l) = self.jobs.lock().unwrap().held.get(job) {
            let _ = l.halt.send(Some(Halt::Cancelled));
        }
    }

    /// roll let go of a job: it stops, and nothing more of it is sent.
    pub fn forget(&self, job: &str) {
        if let Some(l) = self.jobs.lock().unwrap().held.remove(job) {
            let _ = l.halt.send(Some(Halt::Lost));
        }
        self.took.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(w: &Wire) -> Vec<(String, u64)> {
        std::iter::from_fn(|| w.next()).map(|b| Piece::decode(&b).unwrap()).map(|p| (p.job, p.seq)).collect()
    }

    #[tokio::test]
    async fn a_dropped_link_repeats_only_what_roll_hadnt_taken_and_a_loud_job_waits_alone() {
        let w = Wire::default();
        let halts: Vec<_> = ["a", "b"].iter().map(|j| { let (tx, rx) = watch::channel(None); w.open(j, tx); rx }).collect();
        for _ in 0..3 {
            assert!(w.send("a", PieceKind::Output, vec![0; 300 << 10]).await);
        }
        assert!(w.send("b", PieceKind::Output, b"b".to_vec()).await);
        assert_eq!(sent(&w), [("a", 1), ("b", 1), ("a", 2), ("a", 3)].map(|(j, n)| (j.to_string(), n)), "each in its turn");
        // `a` is at its window until roll takes some of it; `b` isn't held up.
        let wait = tokio::time::timeout(std::time::Duration::from_millis(50), w.send("a", PieceKind::Output, vec![0; 300 << 10])).await;
        assert!(wait.is_err());
        assert!(w.send("b", PieceKind::Ended, b"{}".to_vec()).await);
        w.took("a", 1);
        assert!(w.send("a", PieceKind::Output, vec![0; 300 << 10]).await);
        // The link drops; roll has a up to 2 and all of b's output.
        w.relink();
        w.took("a", 2);
        w.took("b", 1);
        assert_eq!(sent(&w), [("b", 2), ("a", 3), ("a", 4)].map(|(j, n)| (j.to_string(), n)));
        w.took("b", 2);
        assert_eq!(w.held(), ["a"], "a job whose end roll has is let go");
        // roll gives `a` up: it stops, and nothing more of it is taken.
        w.forget("a");
        assert_eq!(*halts[0].borrow(), Some(Halt::Lost));
        assert!(!w.send("a", PieceKind::Output, vec![1]).await);
    }
}
