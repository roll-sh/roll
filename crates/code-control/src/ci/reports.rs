//! What a head's checks come to, told to its change as they go: queued, running, how each ended.
//! A head has dozens of checks, each telling a few times, and every telling writes the change,
//! wakes who follows it and may reach its host. So what comes close together goes together, and the
//! more heads this node is running checks for, the closer together that is: the node tells about
//! [`PER_SECOND`] times a second in all, however many pushes come in. The end always goes at once.

use crate::Code;
use crate::db::now;
use crate::model::{ChangeState, Check};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const PER_SECOND: u64 = 100;
/// A person watching sees a check move within this on a quiet node, and within [`LONGEST`] on the
/// busiest.
const SHORTEST: Duration = Duration::from_millis(250);
const LONGEST: Duration = Duration::from_secs(3);

/// Heads this process is running checks for.
static HEADS: AtomicUsize = AtomicUsize::new(0);

fn between(heads: usize) -> Duration {
    Duration::from_millis(heads as u64 * 1000 / PER_SECOND).clamp(SHORTEST, LONGEST)
}

/// One head's.
pub struct Reports<'a> {
    code: &'a Code,
    change: &'a str,
    head: &'a str,
    waiting: parking_lot::Mutex<Vec<Check>>,
    said: tokio::sync::Notify,
}

impl<'a> Reports<'a> {
    pub fn new(code: &'a Code, change: &'a str, head: &'a str) -> Reports<'a> {
        HEADS.fetch_add(1, Ordering::Relaxed);
        Reports { code, change, head, waiting: Default::default(), said: Default::default() }
    }

    /// Whether the change is still at this head, and still waits for its checks.
    pub fn live(&self) -> bool {
        self.at().is_some()
    }

    /// The change's repo, while it's [`live`](Self::live).
    fn at(&self) -> Option<String> {
        let (repo, head, state) = self.code.db.change_at(self.change).ok().flatten()?;
        (head == self.head && matches!(state, ChangeState::Open | ChangeState::Queued)).then_some(repo)
    }

    /// `check` is now as it says. Told soon, in place of what it said before when that wasn't yet.
    pub fn say(&self, check: &Check) {
        let mut check = Check { source: "runner".into(), ..check.clone() };
        // As it happened, not as it's told.
        if check.status != crate::model::CheckStatus::Queued {
            check.started_at.get_or_insert_with(now);
        }
        if check.status.finished() {
            check.finished_at.get_or_insert_with(now);
        }
        {
            let mut waiting = self.waiting.lock();
            match waiting.iter_mut().find(|k| k.name == check.name) {
                Some(k) => {
                    // As its row keeps them (`Db::upsert_checks`).
                    check.started_at = k.started_at.or(check.started_at);
                    check.summary = check.summary.or(k.summary.take());
                    check.url = check.url.or(k.url.take());
                    *k = check;
                }
                None => waiting.push(check),
            }
        }
        self.said.notify_one();
    }

    /// Run `work` (the head's checks), telling what's said meanwhile; all of it is told once this
    /// returns.
    pub async fn during<T>(&self, work: impl Future<Output = T>) -> T {
        let out = tokio::select! {
            biased;
            out = work => out,
            () = self.telling() => unreachable!("it only ends with the work"),
        };
        self.tell();
        out
    }

    async fn telling(&self) {
        loop {
            self.said.notified().await;
            self.tell();
            tokio::time::sleep(between(HEADS.load(Ordering::Relaxed))).await;
        }
    }

    fn tell(&self) {
        let checks = std::mem::take(&mut *self.waiting.lock());
        if checks.is_empty() {
            return;
        }
        // Its result is for an old head, or the repo moved to a node that runs its checks again.
        if !self.at().is_some_and(|repo| self.code.owns_repo(&repo)) {
            return;
        }
        if let Err(e) = self.code.put_checks(self.change, Some(self.head), &checks) {
            tracing::warn!(change = %self.change, checks = checks.len(), error = %e, "recording a change's checks");
        }
    }
}

impl Drop for Reports<'_> {
    fn drop(&mut self) {
        HEADS.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_node_tells_no_more_often_than_a_quiet_one() {
        assert_eq!(between(1), SHORTEST);
        for heads in [25, 100, 299] {
            let a_second = heads as f64 / between(heads).as_secs_f64();
            assert!((a_second - PER_SECOND as f64).abs() < 1.0, "{heads} heads: {a_second} a second");
        }
        assert_eq!(between(10_000), LONGEST);
    }
}
