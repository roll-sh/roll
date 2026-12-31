//! What a node knows of the metadata the other nodes write: it follows their changes (`mq-cluster`)
//! and applies them here. One that can't be applied is kept, and tried again until it can.

use crate::meta::{kind, split_key};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
    /// The version of the first change that isn't applied yet; 0 if that isn't known.
    since: u64,
    /// The same of those that were noted since it was `due`.
    again: Option<u64>,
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
    /// The latest version this node wrote that its clients count on.
    wrote: AtomicU64,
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
        // (Its key is its name.)
        kind::VHOST => return Some(key.into()),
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

    /// Whether a change to the vhost's exchanges, queues or bindings that came with `version` or before is still to be applied, and
    /// it's worth waiting for it. (One that came without a version may be of any time.)
    pub fn lacks(&self, vhost: &str, version: u64) -> bool {
        let of_it = |k: &str, key: &str| [kind::EXCHANGE, kind::QUEUE, kind::BINDING].contains(&k) && split_key(key).first().is_some_and(|v| v == vhost);
        self.has_missed() && self.state.lock().missed.iter().any(|((k, key), m)| !m.unfit && m.since <= version && of_it(k, key))
    }

    /// Nobody waits for this one any more, unless it changes. Whether that's new.
    pub(crate) fn is_unfit(&self, kind: &str, key: &str) -> bool {
        self.state.lock().missed.get_mut(&(kind.into(), key.into())).is_some_and(|m| !std::mem::replace(&mut m.unfit, true))
    }

    /// Whether this change is still to be applied.
    pub(crate) fn waits_for(&self, change: &(String, String)) -> bool {
        self.state.lock().missed.contains_key(change)
    }

    pub(crate) fn wrote(&self, version: i64) {
        self.wrote.fetch_max(version.max(0) as u64, Ordering::AcqRel);
    }

    pub fn last_written(&self) -> u64 {
        self.wrote.load(Ordering::Acquire)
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
        let (mut s, now) = (self.state.lock(), Instant::now());
        let mut due: Vec<_> = s.missed.iter_mut().filter(|((kind, key), m)| m.next <= now && whose(kind, key) == *of).collect();
        if due.is_empty() {
            // (Under the lock that whoever notes a new one takes: either it's seen here, or they start on it.)
            self.done_with(of);
            return None;
        }
        due.sort_by_key(|(_, m)| (m.tries, m.nth));
        let handed_out = due.into_iter().map(|(k, m)| {
            m.again = None;
            (k.clone(), m.last)
        });
        Some(handed_out.collect())
    }

    /// Keep a change that is of no known version, `tried` or not. Returns how often it has failed.
    pub(crate) fn miss(&self, kind: &str, key: &str, tried: bool) -> u32 {
        self.note(kind, key, 0, tried)
    }

    /// Keep a change that came with `version`. (One that was tried has kept its own.)
    pub(crate) fn note(&self, kind: &str, key: &str, version: u64, tried: bool) -> u32 {
        let (mut s, now) = (self.state.lock(), Instant::now());
        s.noted += 1;
        let nth = s.noted;
        let m = s.missed.entry((kind.into(), key.into())).or_insert(Missed { nth, last: nth, tries: 0, next: now, unfit: false, since: version, again: None });
        if !tried {
            m.since = m.since.min(version);
            m.again = Some(m.again.unwrap_or(version).min(version));
        }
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
        let Some(m) = s.missed.get_mut(change) else { return };
        if m.last != last {
            // (Nothing was noted again if it only failed.)
            m.since = m.again.unwrap_or(m.since);
            return;
        }
        s.missed.remove(change);
        self.missed.store(s.missed.len(), Ordering::Release);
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

    #[test]
    fn a_vhosts_own_row_goes_with_all_that_is_in_it() {
        for vhost in ["jobs", "jobs\u{1f}2"] {
            assert_eq!([whose(kind::VHOST, vhost), whose(kind::QUEUE, &crate::meta::key(&[vhost, "q"]))], [Some(vhost.to_string()), Some(vhost.to_string())]);
        }
    }

    #[test]
    fn only_a_change_from_before_is_waited_for() {
        let (p, of, key) = (Picture::default(), Some("jobs".to_string()), crate::meta::key(&["jobs", "q"]));
        p.note(kind::QUEUE, &key, 5, false);
        assert!(!p.lacks("jobs", 4) && p.lacks("jobs", 5) && p.lacks("jobs", 9) && !p.lacks("other", 9));
        // It comes again: the first one counts, until that is applied.
        p.note(kind::QUEUE, &key, 8, false);
        assert!(p.lacks("jobs", 5));
        let (change, last) = p.due(&of).unwrap().remove(0);
        p.note(kind::QUEUE, &key, 11, false);
        p.note(kind::QUEUE, &key, 12, false);
        p.applied(&change, last);
        assert!(!p.lacks("jobs", 10) && p.lacks("jobs", 11));
        // One that fails is waited for as before, and one of no known version whatever is asked for.
        p.due(&of).unwrap();
        p.miss(kind::QUEUE, &key, true);
        assert!(!p.lacks("jobs", 10) && p.lacks("jobs", 11));
        p.miss(kind::QUEUE, &key, false);
        assert!(p.lacks("jobs", 0));
    }
}
