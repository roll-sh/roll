//! Calls that were stopped before they were sent, counted for their record (docs/mcp.md,
//! "Recording an upstream's calls"). The first stop is written at once. The same one again (its
//! caller, what it called and why it was stopped) is counted here, without the database, and added
//! to that record at most every [`EVERY`], outside any request: a caller that keeps asking costs
//! no write a call and slows nobody else's.
//!
//! Each server counts its own, so a stop met on two servers has a record from each. What a server
//! hasn't added yet is lost when it stops: at most [`EVERY`] of counts, never a record.

use super::{Seal, blocking};
use roll_access::Access;
use roll_access::recordings::{self, Caller, NewRecording, StoppedAgain};
use serde_json::json;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a record of a call that was stopped before it was sent holds in place of its content.
pub const STOPPED: &str = "stopped before it was sent: only who called what, and why it was stopped, is kept";

/// How long the same stop counts on one record, from its first.
const TOGETHER: Duration = Duration::from_secs(3600);
/// How often what was counted is added to its records.
const EVERY: Duration = Duration::from_secs(10);
/// Different stops of one upstream counted at once, at most: past it a new one isn't recorded, so
/// one upstream's callers never take another's room.
const EACH_MAX: usize = 200;
/// And of all upstreams together, for the memory.
const HELD_MAX: usize = 20_000;

/// What makes two stops the same.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Stop {
    pub upstream: String,
    pub kind: &'static str,
    pub name: String,
    pub method: String,
    pub outcome: String,
    pub caller: Caller,
}

/// One time it happened.
#[derive(Clone)]
pub(super) struct Time {
    pub at: i64,
    pub status: u16,
    pub duration_ms: i64,
    pub audit: Option<String>,
}

struct Held {
    record: String,
    since: Instant,
    /// Counted and not added yet: how many, and when the first of them was.
    more: i64,
    first_at: i64,
    last: Time,
}

/// Counted, to be added to its record.
struct Due {
    stop: Stop,
    record: String,
    more: i64,
    first_at: i64,
    last: Time,
}

#[derive(Default)]
struct Inner {
    /// By upstream.
    held: HashMap<String, HashMap<Stop, Held>>,
    /// Somebody is already waiting to add what's counted.
    adding: bool,
}

#[derive(Default)]
pub(super) struct Stopped(Mutex<Inner>);

enum Counted {
    /// The first: a record of this id is to be made.
    First(String),
    /// Counted; whether it's now up to the caller to have it added.
    Again(bool),
    /// Too many different ones at once.
    Full,
}

impl Stopped {
    fn count(&self, stop: &Stop, time: &Time, now: Instant) -> Counted {
        let mut inner = self.0.lock().unwrap();
        let i = &mut *inner;
        if i.held.get(&stop.upstream).is_none_or(|own| !own.contains_key(stop)) {
            let full = |held: &HashMap<String, HashMap<Stop, Held>>| held.get(&stop.upstream).is_some_and(|own| own.len() >= EACH_MAX) || held.values().map(HashMap::len).sum::<usize>() >= HELD_MAX;
            if full(&i.held) {
                i.held.retain(|_, own| {
                    own.retain(|_, h| h.more > 0 || now.duration_since(h.since) < TOGETHER);
                    !own.is_empty()
                });
                if full(&i.held) {
                    return Counted::Full;
                }
            }
        }
        match i.held.entry(stop.upstream.clone()).or_default().entry(stop.clone()) {
            Entry::Occupied(mut e) if e.get().more > 0 || now.duration_since(e.get().since) < TOGETHER => {
                let h = e.get_mut();
                if h.more == 0 {
                    h.first_at = time.at;
                }
                h.more += 1;
                h.last = time.clone();
                Counted::Again(!std::mem::replace(&mut i.adding, true))
            }
            e => {
                let record = recordings::new_record_id();
                e.insert_entry(Held { record: record.clone(), since: now, more: 0, first_at: time.at, last: time.clone() });
                Counted::First(record)
            }
        }
    }

    /// What's to be added, and the stops whose hour is over forgotten.
    fn take(&self, now: Instant) -> Vec<Due> {
        let mut i = self.0.lock().unwrap();
        i.adding = false;
        let mut due = Vec::new();
        i.held.retain(|_, own| {
            own.retain(|stop, h| {
                if h.more > 0 {
                    due.push(Due { stop: stop.clone(), record: h.record.clone(), more: std::mem::take(&mut h.more), first_at: h.first_at, last: h.last.clone() });
                }
                now.duration_since(h.since) < TOGETHER
            });
            !own.is_empty()
        });
        due
    }

    /// Its record isn't there: the next one makes another.
    fn forget(&self, stop: &Stop, record: &str) {
        let mut i = self.0.lock().unwrap();
        if let Some(own) = i.held.get_mut(&stop.upstream)
            && own.get(stop).is_some_and(|h| h.record == record)
        {
            own.remove(stop);
        }
    }

    /// Record that `stop` happened. Only its first time waits for the database.
    pub(super) async fn record(self: &Arc<Self>, access: &Arc<Access>, seal: &Arc<dyn Seal>, stop: Stop, time: Time) {
        match self.count(&stop, &time, Instant::now()) {
            Counted::Full | Counted::Again(false) => {}
            Counted::Again(true) => {
                let (all, access, seal) = (self.clone(), access.clone(), seal.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(EVERY).await;
                    all.add(access, seal).await;
                });
            }
            Counted::First(id) => {
                let (a, s, first) = (access.clone(), seal.clone(), stop.clone());
                let made = id.clone();
                let kept = blocking(move || make(&a, &*s, &made, &first, &time, (1, time.at))).await;
                if !matches!(kept, Ok(true)) {
                    self.forget(&stop, &id);
                }
                if let Err(e) = kept {
                    tracing::warn!(error = %e, "a stopped upstream MCP call couldn't be recorded");
                }
            }
        }
    }

    async fn add(self: Arc<Self>, access: Arc<Access>, seal: Arc<dyn Seal>) {
        let due = self.take(Instant::now());
        let added = blocking(move || {
            let again: Vec<StoppedAgain<'_>> = due.iter().map(|d| StoppedAgain { id: &d.record, upstream: &d.stop.upstream, times: d.more, at: d.last.at, status: d.last.status, duration_ms: d.last.duration_ms, audit: d.last.audit.as_deref() }).collect();
            // One whose record is gone (expired, or made room for others) gets a new one, unless
            // its upstream stopped recording.
            for i in access.add_stopped(&again)? {
                let d = &due[i];
                self.forget(&d.stop, &d.record);
                make(&access, &*seal, &recordings::new_record_id(), &d.stop, &d.last, (d.more, d.first_at))?;
            }
            Ok(())
        });
        if let Err(e) = added.await {
            tracing::warn!(error = %e, "stopped upstream MCP calls couldn't be counted");
        }
    }
}

/// A record of `stop`: it happened `times` times since `first_at`, the last one `last`.
fn make(access: &Access, seal: &dyn Seal, id: &str, stop: &Stop, last: &Time, stopped: (i64, i64)) -> roll_access::Result<bool> {
    let sealed = seal.seal(&recordings::bound(&stop.upstream, id), &json!({ "withheld": STOPPED }).to_string()).map_err(roll_access::Error::Internal)?;
    access.keep_recording(&NewRecording {
        id,
        upstream: &stop.upstream,
        at: last.at,
        kind: stop.kind,
        name: &stop.name,
        method: &stop.method,
        caller: &stop.caller,
        outcome: &stop.outcome,
        status: last.status,
        duration_ms: last.duration_ms,
        audit: last.audit.as_deref(),
        cut_bytes: 0,
        sensitive: None,
        stopped: Some(stopped),
        sealed: &sealed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(name: &str) -> Stop {
        Stop { upstream: "mcpu_a".into(), kind: "tool", name: name.into(), method: "tools/call".into(), outcome: "upstream_rate_limited".into(), caller: Caller { grant: Some("tok_a".into()), person: None, operator: false } }
    }
    fn at(ms: i64) -> Time {
        Time { at: ms, status: 429, duration_ms: 1, audit: None }
    }

    /// One write for the first, one for all that follow, and a new record after an hour; a flood
    /// of different ones takes no more than its upstream's share.
    #[test]
    fn the_same_stop_is_counted_and_added_once() {
        let (all, t) = (Stopped::default(), Instant::now());
        let Counted::First(id) = all.count(&stop("a"), &at(1), t) else { panic!("the first is written") };
        assert!(matches!(all.count(&stop("a"), &at(2), t), Counted::Again(true)));
        assert!((3..=1000).all(|n| matches!(all.count(&stop("a"), &at(n), t), Counted::Again(false))));
        let due = all.take(t);
        assert_eq!(due.iter().map(|d| (d.record == id, d.more, d.first_at, d.last.at)).collect::<Vec<_>>(), [(true, 999, 2, 1000)]);
        assert!(all.take(t).is_empty() && matches!(all.count(&stop("a"), &at(1001), t), Counted::Again(true)));
        // Its hour over, what's counted is still added, then the next makes a record of its own.
        let later = t + TOGETHER;
        assert_eq!(all.take(later).len(), 1);
        assert!(matches!(all.count(&stop("a"), &at(9), later), Counted::First(new) if new != id));

        for n in 1..EACH_MAX {
            assert!(matches!(all.count(&stop(&n.to_string()), &at(9), later), Counted::First(_)));
        }
        assert!(matches!(all.count(&stop("one more"), &at(9), later), Counted::Full));
        assert!(matches!(all.count(&Stop { upstream: "mcpu_b".into(), ..stop("one more") }, &at(9), later), Counted::First(_)));
        assert!(matches!(all.count(&stop("one more"), &at(9), later + TOGETHER), Counted::First(_)));
    }
}
