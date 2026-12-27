//! What ends a running statement from outside: a cancel request or statement_timeout, as
//! PostgreSQL's `QueryCancelPending`.
//!
//! PostgreSQL takes the flag down where it raises the error (`ProcessInterrupts`), so the error
//! stands for the requests that came before it and for no later one. Here several threads may look
//! at one request, and an error may be replaced on its way by another one, so the request is
//! counted instead: every look raises it until its error arrives, in a handler (`settle`) or at the
//! client (`forget`, before the next message). A handler settles what the error it catches
//! was raised for; a request that came since is still to be raised, and an error that a
//! function made up by itself (`RAISE query_canceled`) settles nothing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::error::{Error, Result, code};

/// A session's cancel requests.
#[derive(Debug, Default)]
pub struct Cancel {
    /// How many came.
    asked: AtomicU64,
    /// Up to which one they are over.
    spent: AtomicU64,
    /// When the last one came (`clock`).
    at: AtomicU64,
}

/// What an error was raised for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raised {
    /// The requests up to this one (0: none).
    requests: u64,
    /// The statement_timeout that had passed.
    pub(crate) deadline: Option<Instant>,
}

impl Cancel {
    /// A request comes. (Whoever makes it wakes a waiting backend: `txn::locks::interrupt`.)
    pub fn ask(&self) {
        self.at.fetch_max(clock(Instant::now()), Ordering::SeqCst);
        self.asked.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether a request is to end what runs.
    #[inline]
    pub fn due(&self) -> bool {
        self.asked.load(Ordering::Relaxed) > self.spent.load(Ordering::Relaxed)
    }

    /// Every request so far is over: what it was to end has ended.
    pub fn forget(&self) {
        self.spent.fetch_max(self.asked.load(Ordering::SeqCst), Ordering::SeqCst);
    }

    /// A handler catches an error raised for `r`.
    pub(crate) fn settle(&self, r: &Raised) {
        self.spent.fetch_max(r.requests, Ordering::SeqCst);
    }

    /// CHECK_FOR_INTERRUPTS: a request, or statement_timeout past its end.
    #[inline]
    pub fn check(&self, deadline: Option<Instant>) -> Result<()> {
        if self.due() || deadline.is_some_and(|d| Instant::now() > d) {
            return Err(self.error(deadline));
        }
        Ok(())
    }

    /// The error of `check`, for who has seen that one of the two is there. Both: it is for the one that came
    /// first, and the other is still to come. 18.6 looks so often that it raises one after the other.
    #[cold]
    #[inline(never)]
    pub(crate) fn error(&self, deadline: Option<Instant>) -> Error {
        let requests = self.asked.load(Ordering::SeqCst);
        match deadline.filter(|d| Instant::now() >= *d) {
            Some(d) if !self.due() || self.at.load(Ordering::SeqCst) >= clock(d) => timeout(d),
            _ => Error::new(code::QUERY_CANCELED, "canceling statement due to user request").raised_for(Raised { requests, deadline: None }),
        }
    }
}

/// Nanoseconds since the process first asked.
fn clock(t: Instant) -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(|| t.checked_sub(std::time::Duration::from_secs(1)).unwrap_or(t));
    t.saturating_duration_since(start).as_nanos() as u64
}

/// statement_timeout alone, for who can't see the requests.
pub(crate) fn check_timeout(deadline: Option<Instant>) -> Result<()> {
    match deadline {
        Some(d) if Instant::now() > d => Err(timeout(d)),
        _ => Ok(()),
    }
}

fn timeout(d: Instant) -> Error {
    Error::new(code::QUERY_CANCELED, "canceling statement due to statement timeout").raised_for(Raised { requests: 0, deadline: Some(d) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_settles_the_requests_it_was_raised_for() {
        let c = Cancel::default();
        assert!(c.check(None).is_ok());
        c.ask();
        c.ask();
        // (Every thread that looks sees it, until the error has arrived.)
        let e = c.check(None).unwrap_err();
        assert!(c.check(None).is_err());
        c.ask();
        c.settle(&e.raised.unwrap());
        let e = c.check(None).unwrap_err();
        c.settle(&e.raised.unwrap());
        assert!(c.check(None).is_ok());
        c.ask();
        assert!(c.due());
        c.forget();
        assert!(!c.due());
    }

    #[test]
    fn of_a_request_and_a_timeout_the_first_is_raised_first() {
        let user = "canceling statement due to user request";
        let timeout = "canceling statement due to statement timeout";
        let step = || std::thread::sleep(std::time::Duration::from_millis(2));
        // The request, then the timeout.
        let c = Cancel::default();
        c.ask();
        step();
        let d = Instant::now();
        step();
        let e = c.check(Some(d)).unwrap_err();
        assert_eq!((e.message.as_str(), e.raised.unwrap().deadline), (user, None));
        c.settle(&e.raised.unwrap());
        assert_eq!(c.check(Some(d)).unwrap_err().message, timeout);
        // The timeout, then the request.
        let d = Instant::now();
        step();
        c.ask();
        let e = c.check(Some(d)).unwrap_err();
        assert_eq!((e.message.as_str(), e.raised.unwrap().deadline), (timeout, Some(d)));
        c.settle(&e.raised.unwrap());
        assert_eq!(c.check(None).unwrap_err().message, user);
    }
}
