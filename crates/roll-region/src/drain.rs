//! Whether a read region's spool still needs the previous deployment key (docs/secrets/multi-region.md,
//! 4.9: `drained_since`). A batch is MACed under the key its node sealed with; once the home drops
//! `ROLL_SECRET_KEY_PREVIOUS`, a batch MACed under it that's still waiting no longer checks out and
//! is a break, so its reads' audit rows never reach the chain. A product's reseal answers "all" only
//! while every read region's spool is drained under the current key ([`pending`]):
//!
//! - the region's last merge ran under the current key, took everything it found, and finished
//!   within the window (a merge that stopped, or none for a while, says nothing about what waits);
//! - it left nothing waiting (so no batch MACed under another key either);
//! - no node is still writing under another key: a run whose last merged batch was MACed under one
//!   counts as writing for the window after that merge, unless a newer run of the same node merged
//!   since (it restarted onto the current key). An idle node still on the old key isn't seen, as a
//!   node without heartbeats isn't by the reseal: finish the rotation on every region's nodes first.
//!
//! The merger keeps its [`State`] in the product's database after each merge ([`State::after`],
//! written when it changes or [`WRITE_EVERY_MS`] passed), so every home node's health reads the
//! same. A region that's gone for good (its store unreachable, its nodes dead) never drains: the
//! operator retires it ([`may_retire`], [`retire_gap`]), and its batches not merged are reported as
//! a gap ([`crate::spool::Why::Retired`]). Merging goes on: a batch that turns up later is merged
//! then. No I/O here.

use crate::spool::{Break, Cursor, Merged, Waiting, Why};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How recent a region's last whole merge must be for its spool to count as drained, how long a
/// region's merges must have failed before it may be retired, and how long a node whose last batch
/// was MACed under an older key counts as still writing with it.
pub const WINDOW_MS: i64 = 5 * 60_000;
/// A merger writes its unchanged [`State`] at most this often (merges run every second).
pub const WRITE_EVERY_MS: i64 = 60_000;
/// Runs a region's state remembers at most (only those merged within the window are kept).
const RUNS_MAX: usize = 4096;

/// A node's run (`<node>.<start, hex ms>`, the spool writer's name) as the merger last saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// Its last merged batch was MACed under the state's key.
    pub current: bool,
    /// When that batch was merged (the home's clock, ms).
    pub at: i64,
}

/// A region's spool as its merger last left it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The id of the key the merger sealed with (the product's current deployment key's id).
    pub key: String,
    /// When the last merge ran, and why it stopped before taking everything, if it did.
    pub at: i64,
    pub error: Option<String>,
    /// When the last merge under `key` that took everything it found finished.
    pub ok_at: Option<i64>,
    /// When the last merge that took everything it found finished, under any key: a key change
    /// clears `ok_at` but not this, so a region that merged a moment ago is never retired.
    #[serde(default)]
    pub merged_at: Option<i64>,
    /// What the last merge that could see the nodes left (none when it took everything).
    pub waiting: Option<Waiting>,
    /// Runs merged within the window.
    pub runs: BTreeMap<String, Run>,
}

impl State {
    /// The state after `merged`, a merge by a node sealing with `key`, at `now`.
    pub fn after(prev: Option<&State>, key: &str, merged: &Merged, now: i64) -> State {
        let mut s = prev.cloned().unwrap_or_default();
        if s.key != key {
            // What was current under the key before isn't under this one.
            s.key = key.to_string();
            s.ok_at = None;
            for r in s.runs.values_mut() {
                r.current = false;
            }
        }
        s.at = now;
        s.error = merged.error.clone();
        if merged.error.is_none() {
            s.ok_at = Some(now);
            s.merged_at = Some(now);
        }
        if let Some(w) = &merged.waiting {
            s.waiting = Some(w.clone());
        }
        for (run, current) in &merged.appended {
            s.runs.insert(run.clone(), Run { current: *current, at: now });
        }
        s.runs.retain(|_, r| r.at > now - WINDOW_MS - WRITE_EVERY_MS);
        while s.runs.len() > RUNS_MAX {
            let oldest = s.runs.iter().min_by_key(|(_, r)| r.at).map(|(k, _)| k.clone()).expect("not empty");
            s.runs.remove(&oldest);
        }
        s
    }

    /// Whether `written` (what the database has) needs writing again as `self`: it says something
    /// else, or it's [`WRITE_EVERY_MS`] old.
    pub fn changed_from(&self, written: Option<&State>) -> bool {
        let Some(w) = written else { return true };
        let runs = |s: &State| s.runs.iter().map(|(k, r)| (k.clone(), r.current)).collect::<Vec<_>>();
        w.key != self.key || w.error != self.error || w.ok_at.is_some() != self.ok_at.is_some() || w.merged_at.is_some() != self.merged_at.is_some() || w.waiting != self.waiting || runs(w) != runs(self) || self.at - w.at >= WRITE_EVERY_MS
    }

    /// Runs still writing under a key other than `key` at `now`: merged within the window, and no
    /// newer run of the same node merged since.
    pub fn old_key_runs(&self, now: i64, window_ms: i64) -> Vec<String> {
        self.runs
            .iter()
            .filter(|(run, r)| !r.current && r.at + window_ms + WRITE_EVERY_MS > now && !self.superseded(run, r))
            .map(|(run, _)| run.clone())
            .collect()
    }

    /// Whether a newer run of `run`'s node merged since `r` did: its node restarted.
    fn superseded(&self, run: &str, r: &Run) -> bool {
        let (node, start) = split(run);
        self.runs.iter().any(|(other, o)| {
            let (n, s) = split(other);
            n == node && s > start && o.at >= r.at
        })
    }
}

/// A run's node and when it started (`node.<hex ms>`; 0 for a name without one).
fn split(run: &str) -> (&str, u64) {
    run.rsplit_once('.').and_then(|(n, s)| u64::from_str_radix(s, 16).ok().map(|s| (n, s))).unwrap_or((run, 0))
}

/// The operator's retirement of a region gone for good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retired {
    pub at: i64,
    /// Who retired it (the audit row's actor).
    pub by: String,
    /// What was reported as the gap: each node's first batch not merged, through the last known.
    pub gap: Vec<Gap>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub node: String,
    pub batch: u64,
    pub through: u64,
}

/// Why `region`'s spool isn't drained under `key` at `now`, or `None` when it is (or it's retired
/// and hasn't merged since).
pub fn pending(state: Option<&State>, retired: Option<&Retired>, key: &str, now: i64, window_ms: i64) -> Option<String> {
    if let Some(r) = retired
        && state.and_then(|s| s.ok_at).is_none_or(|ok| ok <= r.at)
    {
        return None;
    }
    let Some(s) = state else { return Some("never merged".into()) };
    if s.key != key {
        return Some("not merged under the current key yet".into());
    }
    if let Some(e) = &s.error {
        return Some(format!("its last merge stopped: {e}"));
    }
    match s.ok_at {
        Some(ok) if now - ok <= window_ms => {}
        Some(ok) => return Some(format!("no whole merge for {} s", (now - ok) / 1000)),
        None => return Some("no whole merge under the current key yet".into()),
    }
    if let Some(w) = s.waiting.as_ref().filter(|w| w.batches > 0) {
        return Some(format!("{} batches waiting", w.batches));
    }
    let old = s.old_key_runs(now, window_ms);
    if !old.is_empty() {
        return Some(format!("nodes still writing under an older key: {}", old.join(", ")));
    }
    None
}

/// Whether the operator may retire a region now: only once its merges have failed (or never run)
/// for the window, under whichever key, so a region whose spool still merges is never written off.
pub fn may_retire(state: Option<&State>, now: i64, window_ms: i64) -> Result<(), String> {
    match state.and_then(|s| s.merged_at.max(s.ok_at)) {
        Some(ok) if now - ok <= window_ms => Err(format!("its spool merged {} s ago: it drains on its own, and only a region whose merges have failed for {} s is retired", (now - ok).max(0) / 1000, window_ms / 1000)),
        _ => Ok(()),
    }
}

/// The breaks a retirement reports: each node with batches known to wait, from the first through
/// the last, and each run merged within the window and not followed by a newer run of its node,
/// from the batch after its cursor (anything it wrote after is unknown).
pub fn retire_gap(region: &str, cursors: &BTreeMap<String, Cursor>, state: Option<&State>) -> Vec<Break> {
    let mut gap: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    if let Some(s) = state {
        for run in s.runs.iter().filter(|(run, r)| !s.superseded(run, r)).map(|(run, _)| run) {
            let next = cursors.get(run).map_or(1, |c| c.batch + 1);
            gap.insert(run.clone(), (next, next));
        }
        for (node, range) in s.waiting.iter().flat_map(|w| &w.nodes) {
            gap.insert(node.clone(), *range);
        }
    }
    gap.into_iter().map(|(node, (batch, through))| Break { region: region.to_string(), node, batch, through, why: Why::Retired }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(appended: &[(&str, bool)], waiting: u64, error: Option<&str>) -> Merged {
        Merged {
            appended: appended.iter().map(|(r, c)| (r.to_string(), *c)).collect(),
            waiting: Some(Waiting { batches: waiting, ..Waiting::default() }),
            error: error.map(str::to_string),
            ..Merged::default()
        }
    }

    #[test]
    fn a_region_drains_once_a_whole_merge_under_the_key_leaves_nothing_and_no_node_writes_under_another() {
        let w = WINDOW_MS;
        let s = State::after(None, "k2", &merged(&[("n.10", false)], 0, None), 1_000);
        assert!(pending(Some(&s), None, "k2", 1_000, w).unwrap().contains("n.10"), "a node writing under the old key");
        // It restarted onto the new key: its old run is done.
        let s = State::after(Some(&s), "k2", &merged(&[("n.20", true)], 0, None), 2_000);
        assert_eq!(pending(Some(&s), None, "k2", 2_000, w), None);
        assert!(pending(Some(&s), None, "k3", 2_000, w).is_some(), "another key");
        assert!(pending(Some(&s), None, "k2", 2_000 + w + 1, w).unwrap().contains("no whole merge"));
        let s = State::after(Some(&s), "k2", &merged(&[], 1, Some("down")), 3_000);
        assert!(pending(Some(&s), None, "k2", 3_000, w).unwrap().contains("down"));
        // A key change makes what was current old.
        let s = State::after(Some(&s), "k3", &merged(&[], 0, None), 4_000);
        assert!(pending(Some(&s), None, "k3", 4_000, w).unwrap().contains("n.20"));
        assert_eq!(pending(None, None, "k3", 0, w).as_deref(), Some("never merged"));
    }

    #[test]
    fn only_a_region_whose_merges_failed_for_the_window_is_retired_and_its_waiting_batches_are_the_gap() {
        let s = State::after(None, "k", &merged(&[("n.1", true)], 0, None), 1_000);
        assert!(may_retire(Some(&s), 2_000, WINDOW_MS).is_err());
        let mut s = State::after(Some(&s), "k", &merged(&[], 2, Some("down")), 1_000 + WINDOW_MS + 1);
        s.waiting.as_mut().unwrap().nodes.insert("n.2".into(), (1, 2));
        assert!(may_retire(Some(&s), s.at, WINDOW_MS).is_ok());
        let cursors = BTreeMap::from([("n.1".to_string(), Cursor { batch: 7, hash: String::new() })]);
        let gap: Vec<(String, u64, u64)> = retire_gap("eu", &cursors, Some(&s)).into_iter().map(|b| (b.node, b.batch, b.through)).collect();
        assert_eq!(gap, [("n.1".into(), 8, 8), ("n.2".into(), 1, 2)]);
        let r = Retired { at: s.at, by: "operator".into(), gap: Vec::new() };
        assert_eq!(pending(Some(&s), Some(&r), "k", s.at, WINDOW_MS), None, "retired");
        let back = State::after(Some(&s), "k", &merged(&[], 1, None), s.at + 1);
        assert!(pending(Some(&back), Some(&r), "k", s.at + 1, WINDOW_MS).is_some(), "merging again: its own state decides");
    }

    #[test]
    fn a_region_that_merged_under_the_old_key_moments_ago_isnt_retired_after_a_key_change() {
        let s = State::after(None, "k1", &merged(&[("n.1", true)], 0, None), 1_000);
        // The first merge under the new key fails: nothing merged under it yet, but the region
        // merged everything seconds ago.
        let s = State::after(Some(&s), "k2", &merged(&[], 1, Some("down")), 3_000);
        assert_eq!(s.ok_at, None);
        assert!(may_retire(Some(&s), 4_000, WINDOW_MS).unwrap_err().contains("merged 3 s ago"));
        assert!(may_retire(Some(&s), 1_000 + WINDOW_MS + 1, WINDOW_MS).is_ok(), "failing for the window since");
        // A state written before `merged_at` existed reads as none.
        let old: State = serde_json::from_str(r#"{"key":"k","at":1,"error":null,"ok_at":1,"waiting":null,"runs":{}}"#).unwrap();
        assert_eq!((old.merged_at, may_retire(Some(&old), 2, WINDOW_MS).is_err()), (None, true));
    }
}
