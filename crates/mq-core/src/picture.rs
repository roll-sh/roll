//! What a node knows of the metadata the other nodes write: it follows their changes (`mq-cluster`)
//! and applies them here. One that can't be applied is kept, and tried again until it can.

use crate::meta::{kind, split_key};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use tracing::{error, info};

/// How often it's said that this node still doesn't know all.
const SAY_AGAIN: Duration = Duration::from_secs(60);

/// Between two tries of one change, at most.
const TRY_AGAIN: Duration = Duration::from_secs(30);

/// A change that is to be tried again.
struct Missed {
    /// It came as the `nth`, and was last noted as the `last`.
    nth: u64,
    last: u64,
    tries: u32,
    next: Instant,
    /// It could be read, but not applied: it won't be better for waiting.
    unfit: bool,
}

#[derive(Default)]
struct State {
    /// By kind and key.
    missed: HashMap<(String, String), Missed>,
    noted: u64,
    /// Since when the changes can't be read.
    unread: Option<Instant>,
    /// Since when this node doesn't know all, and when that was last said.
    behind: Option<(Instant, Instant)>,
}

#[derive(Default)]
pub struct Picture {
    state: Mutex<State>,
    /// `state.missed.len()`.
    missed: AtomicUsize,
    /// Changes are applied one after another: of two for the same key the later one stays.
    pub(crate) applying: tokio::sync::Mutex<()>,
    /// The latest version this node wrote that its clients count on.
    wrote: AtomicU64,
}

impl Picture {
    /// Whether the changes could be read.
    pub fn read(&self, could: bool) {
        let mut s = self.state.lock();
        s.unread = if could { None } else { s.unread.or(Some(Instant::now())) };
        s.say();
    }

    pub fn has_missed(&self) -> bool {
        self.missed.load(Ordering::Acquire) > 0
    }

    /// Whether changes to the vhost's exchanges, queues or bindings are among those to be tried again, and
    /// it's worth waiting for them.
    pub fn has_missed_in(&self, vhost: &str) -> bool {
        let of_it = |k: &str, key: &str| [kind::EXCHANGE, kind::QUEUE, kind::BINDING].contains(&k) && split_key(key).first() == Some(&vhost);
        self.has_missed() && self.state.lock().missed.iter().any(|((k, key), m)| !m.unfit && of_it(k, key))
    }

    /// Nobody waits for this one any more, unless it changes. Whether that's new.
    pub(crate) fn is_unfit(&self, kind: &str, key: &str) -> bool {
        self.state.lock().missed.get_mut(&(kind.into(), key.into())).is_some_and(|m| !std::mem::replace(&mut m.unfit, true))
    }

    pub(crate) fn wrote(&self, version: i64) {
        self.wrote.fetch_max(version.max(0) as u64, Ordering::AcqRel);
    }

    pub fn last_written(&self) -> u64 {
        self.wrote.load(Ordering::Acquire)
    }

    /// The changes (kind, key) it's time to try, each with what [`Picture::applied`] asks for. Those
    /// tried least come first: some that always fail don't keep the others waiting.
    pub(crate) fn due(&self) -> Vec<((String, String), u64)> {
        let (s, now) = (self.state.lock(), Instant::now());
        let mut due: Vec<_> = s.missed.iter().filter(|(_, m)| m.next <= now).collect();
        due.sort_by_key(|(_, m)| (m.tries, m.nth));
        due.into_iter().map(|(k, m)| (k.clone(), m.last)).collect()
    }

    /// Keep a change, `tried` or not. Returns how often it has failed.
    pub(crate) fn miss(&self, kind: &str, key: &str, tried: bool) -> u32 {
        let (mut s, now) = (self.state.lock(), Instant::now());
        s.noted += 1;
        let nth = s.noted;
        let m = s.missed.entry((kind.into(), key.into())).or_insert(Missed { nth, last: nth, tries: 0, next: now, unfit: false });
        m.last = nth;
        m.tries += tried as u32;
        m.unfit &= tried;
        m.next = now + if tried { (Duration::from_secs(1) * m.tries).min(TRY_AGAIN) } else { Duration::ZERO };
        let tries = m.tries;
        self.missed.store(s.missed.len(), Ordering::Release);
        tries
    }

    /// The change that was `due` is applied. One noted again since stays: a vhost that has just
    /// woken up may have kept it for afterwards.
    pub(crate) fn applied(&self, change: &(String, String), last: u64) {
        let mut s = self.state.lock();
        if s.missed.get(change).is_some_and(|m| m.last == last) {
            s.missed.remove(change);
            self.missed.store(s.missed.len(), Ordering::Release);
        }
    }

    /// The changes at hand have been gone through.
    pub(crate) fn passed(&self) {
        self.state.lock().say();
    }
}

impl State {
    fn say(&mut self) {
        let now = Instant::now();
        // (A change that waits for its first try isn't late.)
        let failed = self.missed.values().filter(|m| m.tries > 0).count();
        match (&mut self.behind, failed > 0 || self.unread.is_some()) {
            (None, false) => {}
            (behind @ None, true) => *behind = Some((now, now)),
            (Some((since, said)), true) => {
                if said.elapsed() >= SAY_AGAIN {
                    *said = now;
                    let (for_s, unread_s) = (since.elapsed().as_secs(), self.unread.map_or(0, |t| t.elapsed().as_secs()));
                    error!(for_s, unread_s, failed, "this node may not know every queue: metadata changes of other nodes can't be read or applied");
                }
            }
            (Some((since, _)), false) => {
                info!(for_s = since.elapsed().as_secs(), "this node knows all metadata changes again");
                self.behind = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_noted_again_while_it_was_applied_stays() {
        let p = Picture::default();
        p.miss("queue", "jobs", false);
        let (change, last) = p.due().remove(0);
        p.miss("queue", "jobs", false);
        p.applied(&change, last);
        assert!(p.has_missed());
        let (change, last) = p.due().remove(0);
        p.applied(&change, last);
        assert!(!p.has_missed());
    }
}
