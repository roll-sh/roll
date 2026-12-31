//! What a node knows of the metadata the other nodes write: it follows their changes (`mq-cluster`)
//! and applies them here. One that can't be applied is kept, and tried again until it can.

use crate::meta::{kind, split_key};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    /// Whose changes are being applied: those of a vhost, or of none, one after another, so of two for the same key the
    /// later one stays.
    at_work: tokio::sync::watch::Sender<HashSet<Option<String>>>,
    places: Places,
    /// The node stops: nothing is applied any more.
    closed: AtomicBool,
}

/// How many of the workers' questions to the metadata are under way at a time. It answers one after the other: whoever else asks,
/// a client that declares something above all, waits behind so many and not behind one for each vhost.
struct Places(tokio::sync::Semaphore);

impl Default for Places {
    fn default() -> Self {
        Places(tokio::sync::Semaphore::new(8))
    }
}

/// The vhost that a change is about. All of its changes are applied in their order: a queue finds its vhost, permissions given anew
/// aren't taken away with those of a vhost that was deleted, and a queue that's being opened gets the policy that comes meanwhile.
fn whose(kind: &str, key: &str) -> Option<String> {
    let nth = match kind {
        kind::USER | kind::GLOBAL_PARAMETER => return None,
        // (Its component comes first.)
        kind::PARAMETER => 1,
        _ => 0,
    };
    split_key(key).get(nth).map(|v| v.to_string())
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

    /// Whose changes it's time to try and nobody does yet: whoever asks does, until [`Picture::done_with`] them.
    pub(crate) fn start_on(&self) -> Vec<Option<String>> {
        let (s, now) = (self.state.lock(), Instant::now());
        // (Asked under the lock under which it's said: whoever starts here is seen by `close`.)
        if self.is_closed() {
            return Vec::new();
        }
        let due: HashSet<Option<String>> = s.missed.iter().filter(|(_, m)| m.next <= now).map(|((kind, key), _)| whose(kind, key)).collect();
        let mut new = Vec::new();
        self.at_work.send_if_modified(|w| {
            new = due.into_iter().filter(|of| w.insert(of.clone())).collect();
            !new.is_empty()
        });
        new
    }

    /// A question to the metadata for a change that's being applied. (The place is held for it alone, never while something else
    /// is waited for.)
    pub async fn asks<T>(&self, question: impl Future<Output = T>) -> T {
        let _place = self.places.0.acquire().await;
        question.await
    }

    pub(crate) fn done_with(&self, of: &Option<String>) {
        self.at_work.send_modify(|w| {
            w.remove(of);
        });
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// No change is applied from now on: whoever is at one ends it first, `most` is how long that may take.
    pub(crate) async fn close(&self, most: Duration) {
        {
            let _s = self.state.lock();
            self.closed.store(true, Ordering::Release);
        }
        let _ = tokio::time::timeout(most, self.at_rest(|w| w.is_empty())).await;
    }

    /// Until those whose changes are being applied are as wanted.
    pub(crate) async fn at_rest(&self, wanted: impl Fn(&HashSet<Option<String>>) -> bool) {
        let _ = self.at_work.subscribe().wait_for(|w| wanted(w)).await;
    }

    /// The changes (kind, key) of `of` that it's time to try, each with what [`Picture::applied`] asks for. Those
    /// tried least come first: some that always fail don't keep the others waiting. None: there are none, and nobody is at
    /// work on them any more.
    pub(crate) fn due(&self, of: &Option<String>) -> Option<Vec<((String, String), u64)>> {
        let (s, now) = (self.state.lock(), Instant::now());
        let mut due: Vec<_> = s.missed.iter().filter(|((kind, key), m)| m.next <= now && whose(kind, key) == *of).collect();
        if due.is_empty() {
            // (Under the lock that whoever notes a new one takes: either it's seen here, or they start on it.)
            self.done_with(of);
            return None;
        }
        due.sort_by_key(|(_, m)| (m.tries, m.nth));
        Some(due.into_iter().map(|(k, m)| (k.clone(), m.last)).collect())
    }

    /// Keep a change, `tried` or not. Returns how often it has failed.
    pub(crate) fn miss(&self, kind: &str, key: &str, tried: bool) -> u32 {
        let (mut s, now) = (self.state.lock(), Instant::now());
        s.noted += 1;
        let nth = s.noted;
        let m = s.missed.entry((kind.into(), key.into())).or_insert(Missed { nth, last: nth, tries: 0, next: now });
        m.last = nth;
        m.tries += tried as u32;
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
        let (p, of) = (Picture::default(), Some("jobs".to_string()));
        p.miss("queue", "jobs", false);
        let (change, last) = p.due(&of).unwrap().remove(0);
        p.miss("queue", "jobs", false);
        p.applied(&change, last);
        assert!(p.has_missed());
        let (change, last) = p.due(&of).unwrap().remove(0);
        p.applied(&change, last);
        assert!(!p.has_missed());
    }
}
