//! The policy as this server last read it, for every request that goes by it: one query every few
//! seconds, one at a time however slow the database is, and the last answer while it can't be read
//! (docs/permissions.md, "Guardrails", "A policy that can't be read isn't 'no policy'").

use crate::{Policy, Result, guardrails};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// A request reads it without a query for this long: a change reaches every node within it.
const FRESH: Duration = Duration::from_secs(10);

/// After a read that failed: how long until the next one.
const RETRY: Duration = Duration::from_secs(1);

/// While it can't be read: how long the last one read stays in force. Longer than a slow database
/// or a release takes, so neither is noticed; an end all the same, so a server left behind doesn't
/// go by guardrails that were changed since for as long as it runs.
const KEPT: Duration = Duration::from_secs(3600);

#[derive(Default)]
struct State {
    /// The last one read, and when.
    policy: Option<(Instant, Policy)>,
    /// Not read again before then, whether the last read worked or not.
    until: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Kept {
    state: Mutex<State>,
    /// Held by the one request that reads it.
    reading: Mutex<()>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `f` waits: the runtime's thread is handed back meanwhile, so that `/healthz`, the supervisor's
/// signals and what needs no policy go on however many requests wait.
fn waiting<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};
    if Handle::try_current().is_ok_and(|h| h.runtime_flavor() == RuntimeFlavor::MultiThread) { tokio::task::block_in_place(f) } else { f() }
}

impl Kept {
    /// `p` is the policy as it's stored now.
    pub(crate) fn keep(&self, p: Policy) {
        self.keep_read(p, Instant::now());
    }

    /// `p` is the policy a read that began at `began` found, unless one read or saved since is
    /// kept. Read again soon while nobody knows which repos it names.
    pub(crate) fn keep_read(&self, p: Policy, began: Instant) {
        let fresh = if p.repos_unread.is_some() { RETRY } else { FRESH };
        let mut state = locked(&self.state);
        if state.policy.as_ref().is_none_or(|(read, _)| *read <= began) {
            *state = State { policy: Some((began, p)), until: Some(Instant::now() + fresh) };
        }
    }

    /// The last one read. `Err` (503 `unavailable`): none was, or none for [`KEPT`].
    pub(crate) fn last(&self, now: Instant) -> Result<Policy> {
        match &locked(&self.state).policy {
            Some((read, p)) if now.duration_since(*read) < KEPT => Ok(p.clone()),
            _ => Err(guardrails::unsure()),
        }
    }

    /// What `read` answers (it keeps what it read), else the last one.
    pub(crate) fn read(&self, read: impl FnOnce() -> Result<Policy>) -> Result<Policy> {
        read().or_else(|_| {
            let now = Instant::now();
            locked(&self.state).until = Some(now + RETRY);
            self.last(now)
        })
    }

    /// The policy, `read` when it's due. One request reads it; the others go on with the last one,
    /// or, where there's none, wait for that one's answer, a failure too.
    pub(crate) fn now(&self, read: impl FnOnce() -> Result<Policy>) -> Result<Policy> {
        if !self.due() {
            return self.last(Instant::now());
        }
        let _reading = match self.reading.try_lock() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => match self.last(Instant::now()) {
                Ok(p) => return Ok(p),
                Err(_) => waiting(|| locked(&self.reading)),
            },
        };
        // Read while this one waited.
        if !self.due() {
            return self.last(Instant::now());
        }
        self.read(read)
    }

    fn due(&self) -> bool {
        locked(&self.state).until.is_none_or(|t| Instant::now() >= t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// However many requests wait on a slow database, one reads the policy; and one that can't be
    /// read stays in force for a while, not for good.
    #[test]
    fn one_request_reads_the_policy_and_the_last_one_holds_for_a_while() {
        let reads = AtomicUsize::new(0);
        let ten = |kept: &Kept, stored: Option<&Policy>, ok: bool| {
            reads.store(0, Ordering::SeqCst);
            std::thread::scope(|s| {
                for _ in 0..10 {
                    s.spawn(|| {
                        let answer = kept.now(|| {
                            reads.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(200));
                            let p = stored.cloned().ok_or_else(guardrails::unsure)?;
                            kept.keep(p.clone());
                            Ok(p)
                        });
                        assert_eq!(answer.is_ok_and(|p| p.require_expiry), ok);
                    });
                }
            });
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        };
        ten(&Kept::default(), None, false);
        let kept = Kept::default();
        let stored = Policy { require_expiry: true, ..Default::default() };
        ten(&kept, Some(&stored), true);

        // Due again, and someone is reading it: nobody else waits.
        locked(&kept.state).until = None;
        let reading = locked(&kept.reading);
        assert_eq!(kept.now(|| panic!("a second read")).unwrap(), stored);
        drop(reading);
        // It can't be read: the last one, until it's too old.
        assert_eq!(kept.now(|| Err(guardrails::unsure())).unwrap(), stored);
        assert!(kept.last(Instant::now() + KEPT).is_err());

        // Saved while an earlier read was still on its way: that one doesn't undo it.
        let began = Instant::now();
        std::thread::sleep(Duration::from_millis(1));
        kept.keep(Policy::default());
        kept.keep_read(stored, began);
        assert_eq!(kept.last(Instant::now()).unwrap(), Policy::default());
    }
}
